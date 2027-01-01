use super::*;
use crate::container_cf::{ContainerError, workspace_blob, workspace_call};
use nacho_contracts::exec::{ExecRequest, ExecResult, RepoHydration};
use nacho_contracts::services;
use nacho_contracts::workspace_git::{SandboxTarget, WorkspaceGitAccessReq, WorkspaceGitAccessRes};
use nacho_kernel::{Context, Payload};
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use worker::{Env, Storage, send::SendWrapper};

type ContainerResult<T> = std::result::Result<T, ContainerError>;

pub(crate) struct Store {
    storage: SendWrapper<Storage>,
    owner_do: Option<String>,
    tables_ready: Arc<AtomicBool>,
}

impl Store {
    pub(crate) fn new(storage: Storage) -> Self {
        Self {
            storage: SendWrapper::new(storage),
            owner_do: None,
            tables_ready: Arc::new(AtomicBool::new(false)),
        }
    }

    pub(crate) fn with_owner(mut self, id: String) -> Self {
        self.owner_do = Some(id);
        self
    }

    pub(crate) fn sql(&self) -> worker::SqlStorage {
        self.storage.sql()
    }
}

fn query_sql(sql_store: &worker::SqlStorage, sql: &str, args: &[&str]) -> Result<Vec<String>> {
    #[derive(Deserialize)]
    struct Row {
        data: String,
    }
    let cursor = sql_store
        .exec(sql, args.iter().map(|s| (*s).into()).collect::<Vec<_>>())
        .map_err(err)?;
    if !sql.starts_with("SELECT") {
        return Ok(vec![]);
    }
    let rows: Vec<Row> = cursor.to_array().map_err(err)?;
    Ok(rows.into_iter().map(|r| r.data).collect())
}
impl Database for Store {
    fn query(&self, sql: &str, args: &[&str]) -> Result<Vec<String>> {
        query_sql(&self.storage.sql(), sql, args)
    }
    fn atomic<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T> {
        self.ensure_tables()?;
        self.storage
            .transaction_sync(|| f().map_err(worker::Error::RustError))
            .map_err(err)
    }
    fn now(&self) -> u64 {
        js_sys::Date::now() as u64
    }
    fn ensure_tables(&self) -> Result<()> {
        if self.tables_ready.load(Ordering::Relaxed) {
            return Ok(());
        }
        for sql in SCHEMA_SQL {
            self.query(sql, &[])?;
        }
        self.storage
            .transaction_sync(|| {
                super::migration::migrate_overlay(self).map_err(worker::Error::RustError)
            })
            .map_err(err)?;
        self.tables_ready.store(true, Ordering::Relaxed);
        Ok(())
    }
}
pub(crate) fn status(db: &Store, id: &str) -> Result<Status> {
    Broker { db, id }.ensure_state()
}

enum SandboxOwner<'a> {
    Container(&'a Env,&'a Store),
    Boat(&'a Context, bool),
}
impl SandboxOwner<'_> {
    async fn call<T: DeserializeOwned>(
        &self,
        id: &str,
        method: &str,
        mut body: Value,
    ) -> ContainerResult<T> {
        match self {
            Self::Container(env,db) => workspace_call(env,&db.sql(), id, method, body).await,
            Self::Boat(ctx, handoff) => {
                if *handoff {
                    body["_idle_handoff"] = json!(true);
                }
                body["session_id"] = json!(id);
                let op = format!("workspace_{}", method.replace('/', "_"));
                ctx.call_service(
                    "service.sandbox.boat",
                    &op,
                    Payload::json(&body).map_err(err)?,
                )
                .await
                .map_err(err)?
                .parse_json()
                .map_err(|error| ContainerError::from(err(error)))
            }
        }
    }
    async fn get(&self, id: &str, key: &str) -> Result<Vec<u8>> {
        match self {
            Self::Container(env, db) => Ok(workspace_blob(env, &db.sql(), id, key, None).await?),
            Self::Boat(..) => {
                let v: Value = self.call(id, "blob/get", json!({"hash":key})).await?;
                serde_json::from_value(v["bytes"].clone()).map_err(err)
            }
        }
    }
    async fn get_batch(&self, id: &str, keys: &[String]) -> Result<Blobs> {
        if keys.is_empty() {
            return Ok(Blobs::new());
        }
        match self {
            Self::Container(..) => self.get_individual(id, keys).await,
            Self::Boat(..) => self.boat_get_batch(id, keys).await,
        }
    }
    async fn get_individual(&self, id: &str, keys: &[String]) -> Result<Blobs> {
        let mut out = Blobs::new();
        for key in keys {
            out.insert(key.clone(), self.get(id, key).await?);
        }
        Ok(out)
    }
    async fn boat_get_batch(&self, id: &str, keys: &[String]) -> Result<Blobs> {
        let mut out = Blobs::new();
        let mut idx = 0usize;
        while idx < keys.len() {
            let end = (idx + 64).min(keys.len());
            let slice = &keys[idx..end];
            let Ok(v) = self
                .call::<Value>(
                    id,
                    "blob/get_batch",
                    json!({"hashes": slice, "max_bytes": 1_048_576}),
                )
                .await
            else {
                out.extend(self.get_individual(id, &keys[idx..]).await?);
                return Ok(out);
            };
            let Some(map) = v["blobs"].as_object() else {
                out.extend(self.get_individual(id, &keys[idx..]).await?);
                return Ok(out);
            };
            let mut advanced = 0usize;
            for key in slice {
                let Some(encoded) = map.get(key).and_then(Value::as_str) else {
                    break;
                };
                out.insert(key.clone(), STANDARD.decode(encoded).map_err(err)?);
                advanced += 1;
            }
            if advanced == 0 {
                out.extend(self.get_individual(id, &keys[idx..]).await?);
                return Ok(out);
            }
            idx += advanced;
        }
        Ok(out)
    }
}
pub(super) fn keys(entry: &ManifestEntry) -> &[String] {
    if entry.kind == EntryKind::Dir {
        &[]
    } else if entry.chunks.is_empty() {
        std::slice::from_ref(&entry.hash)
    } else {
        &entry.chunks
    }
}
impl Broker<'_, Store> {
    async fn sync_commit_blobs(
        &self,
        remote: &SandboxOwner<'_>,
        commit: &WorkspaceCommit,
        inline: &Blobs,
    ) -> Result<Blobs> {
        let mut seen = std::collections::BTreeSet::new();
        let mut missing = Vec::new();
        for change in &commit.changes {
            let Some(entry) = &change.entry else {
                continue;
            };
            for key in keys(entry) {
                if !seen.insert(key.clone()) {
                    continue;
                }
                if let Some(data) = inline.get(key) {
                    self.put(key, data)?;
                } else if !self.has_blob(key)? {
                    missing.push(key.clone());
                }
            }
        }
        let fetched = remote.get_batch(self.id, &missing).await?;
        for (key, data) in &fetched {
            self.put(key, data)?;
        }
        Ok(fetched)
    }

    fn summary_blobs(
        &self,
        commit: &WorkspaceCommit,
        inline: &Blobs,
        fetched: &Blobs,
    ) -> Result<Blobs> {
        let mut blobs = Blobs::new();
        for change in &commit.changes {
            let Some(entry) = &change.entry else {
                continue;
            };
            if entry.kind != EntryKind::File
                || entry.size > 65536
                || blobs.contains_key(&entry.hash)
            {
                continue;
            }
            let data = if let Some(data) = inline.get(&entry.hash).or_else(|| fetched.get(&entry.hash))
            {
                data.clone()
            } else {
                self.blob(&entry.hash)?
            };
            blobs.insert(entry.hash.clone(), data);
        }
        Ok(blobs)
    }

    async fn replay(
        &self,
        remote: &SandboxOwner<'_>,
        epoch: u64,
        res: &WorkspaceCommitRes,
        mut out: Option<&mut ExecResult>,
    ) -> Result<()> {
        let s = self.status()?;
        if s.epoch != epoch {
            return Err("owner fenced".into());
        }
        let commits = match &res.commit {
            Some(c) if c.parent_seq == s.mirror_seq => vec![c.clone()],
            _ if s.mirror_seq >= res.head_seq => vec![],
            _ => {
                remote
                    .call::<WorkspaceChangesRes>(
                        self.id,
                        "changes",
                        json!({"seq":s.mirror_seq,"epoch":epoch}),
                    )
                    .await?
                    .commits
            }
        };
        let empty = Blobs::new();
        for c in commits {
            if c.epoch != epoch {
                return Err("stale commit".into());
            }
            let fetched = self.sync_commit_blobs(remote, &c, &res.inline_blobs).await?;
            if let Some(out) = out.as_deref_mut() {
                let blobs = self.summary_blobs(&c, &res.inline_blobs, &fetched)?;
                for change in &c.changes {
                    summarize(out, change, &blobs);
                }
            }
            self.apply_commit(&c, &empty)?;
        }
        if self.status()?.mirror_seq < res.head_seq {
            return Err("incomplete workspace replay".into());
        }
        Ok(())
    }
}
fn summarize(out: &mut ExecResult, c: &WorkspaceChange, blobs: &Blobs) {
    if let Some(e) = &c.entry
        && e.kind == EntryKind::File
        && e.size <= 65536
        && let Some(data) = blobs.get(&e.hash)
        && let Ok(text) = std::str::from_utf8(data)
    {
        out.file_changes.insert(c.path.clone(), text.into());
        out.deleted_files.retain(|p| p != &c.path);
    } else if c.entry.is_none() {
        out.file_changes.remove(&c.path);
        out.deleted_files.push(c.path.clone());
    }
}

pub(super) fn load_repo_hydration(db: &Store, id: &str) -> Option<RepoHydration> {
    crate::storage_do::read_kv::<RepoHydration>(&db.sql(), "repo_hydration", id)
        .ok()
        .flatten()
}

fn has_git_binding(db: &Store, id: &str) -> bool {
    crate::git_cf::db::Db::from_sql(db.sql())
        .load_binding_for_workspace(id)
        .ok()
        .flatten()
        .is_some()
}

fn has_repo_source(hydration: Option<&RepoHydration>, bound: bool) -> bool {
    bound
        || hydration.is_some_and(|h| {
            h.bundle_base64
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
                || h.remote_url
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty())
        })
}

async fn mint_hydrate_handle(
    db: &Store,
    ctx: &Context,
    workspace_id: &str,
    logical_id: &str,
) -> Option<String> {
    let payload = json!({
        "session_id": workspace_id,
        "workspace_session_id": workspace_id,
        "root_session_id": crate::worker_app::turns::session_root(&db.sql(), logical_id),
        "logical_session_id": logical_id,
        "kind": "user",
        "scope_read": true,
        "scope_intent": false,
        "deadline_ms": 180_000,
    });
    let out = ctx
        .call_service(
            services::WORKSPACE_GIT,
            "mint_handle",
            Payload::json(&payload).ok()?,
        )
        .await
        .ok()?;
    let value: Value = out.parse_json().ok()?;
    value["handle"]
        .as_str()
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .map(str::to_owned)
}

async fn finish_hydrate_handle(ctx: &Context, handle: &str) {
    if let Ok(req) = Payload::json(&json!({ "handle": handle })) {
        let _ = ctx
            .call_service(services::WORKSPACE_GIT, "finish_git", req)
            .await;
    }
}

pub(crate) struct ContainerAttachCtx<'a> {
    pub ctx: Option<&'a Context>,
    pub hydration: Option<&'a RepoHydration>,
    pub logical_id: &'a str,
    pub boot_id: Option<&'a str>,
}

async fn redeem_container_git(
    db: &Store,
    ctx: &Context,
    id: &str,
    attach: &ContainerAttachCtx<'_>,
) -> Option<(String, BTreeMap<String, String>, Value)> {
    let handle = mint_hydrate_handle(db, ctx, id, attach.logical_id).await?;
    let begin_req = WorkspaceGitAccessReq {
        session_id: id.to_owned(),
        root_session_id: String::new(),
        handle: handle.clone(),
        logical_session_id: Some(attach.logical_id.to_owned()),
        invocation: None,
        target: SandboxTarget {
            provider_id: "cloudflare".to_owned(),
            provider_service: "service.sandbox.cloudflare".to_owned(),
            instance_id: id.to_owned(),
            instance_generation: 1,
            boot_id: attach.boot_id.map(str::to_owned),
        },
    };
    let mut env_vars = BTreeMap::new();
    let mut helper = Value::Null;
    if let Ok(payload) = Payload::json(&begin_req)
        && let Ok(out) = ctx
            .call_service(services::WORKSPACE_GIT, "begin_git", payload)
            .await
        && let Ok(access) = out.parse_json::<WorkspaceGitAccessRes>()
    {
        env_vars = access.env;
        if !access.helper_version.trim().is_empty() && !access.helper_source.is_empty() {
            helper = json!({"version": access.helper_version, "source": access.helper_source});
        }
    }
    Some((handle, env_vars, helper))
}

async fn hydrate_container_repo(
    db: &Store,
    env: &Env,
    id: &str,
    attach: &ContainerAttachCtx<'_>,
) -> ContainerResult<bool> {
    let stored = load_repo_hydration(db, id);
    let hydration = attach.hydration.or(stored.as_ref());
    if !has_repo_source(hydration, has_git_binding(db, id)) {
        return Ok(false);
    }
    let redeemed = match attach.ctx {
        Some(ctx) => redeem_container_git(db, ctx, id, attach).await,
        None => None,
    };
    let (handle, env_vars, helper) = match redeemed {
        Some((h, e, hp)) => (Some(h), e, hp),
        None => (None, BTreeMap::new(), Value::Null),
    };
    let body = json!({
        "remote_url": hydration.and_then(|h| h.remote_url.clone()),
        "branch": hydration.and_then(|h| h.branch.clone()),
        "commit": hydration.and_then(|h| h.commit.clone()),
        "bundle_base64": hydration.and_then(|h| h.bundle_base64.clone()),
        "patch": hydration.and_then(|h| h.patch.clone()),
        "prerequisites": hydration.map(|h|&h.prerequisites).cloned().unwrap_or_default(),
        "env": env_vars,
        "helper": helper,
    });
    let res: ContainerResult<Value> = workspace_call(env,&db.sql(), id, "hydrate-repo", body).await;
    if let (Some(ctx), Some(h)) = (attach.ctx, handle.as_deref()) {
        finish_hydrate_handle(ctx, h).await;
    }
    res?;
    Ok(true)
}

pub(crate) async fn attach_container(
    db: &Store,
    env: &Env,
    id: &str,
    attach: &ContainerAttachCtx<'_>,
) -> ContainerResult<u64> {
    let info: WorkspaceInfo = workspace_call(env,&db.sql(), id, "info", json!({})).await?;
    let binding = Owner {
        kind: "container",
        instance: id,
        info: &info,
    };
    promote(
        env,
        &Broker { db, id },
        &SandboxOwner::Container(env,db),
        binding,
        attach,
    )
    .await
}

impl SandboxOwner<'_> {
    async fn put(&self, id: &str, key: &str, bytes: Vec<u8>) -> ContainerResult<()> {
        match self {
            Self::Container(env,db) => {
                workspace_blob(env,&db.sql(), id, key, Some(bytes)).await?;
            }
            Self::Boat(..) => {
                let _: Value = self
                    .call(id, "blob/put", json!({"hash":key,"bytes":bytes}))
                    .await?;
            }
        }
        Ok(())
    }

    async fn put_batch(&self, id: &str, items: Vec<(String, Vec<u8>)>) -> ContainerResult<()> {
        if items.is_empty() {
            return Ok(());
        }
        if matches!(self, Self::Boat(..)) {
            let mut map = serde_json::Map::with_capacity(items.len());
            for (key, bytes) in &items {
                map.insert(key.clone(), Value::String(STANDARD.encode(bytes)));
            }
            if self
                .call::<Value>(id, "blob/put_batch", json!({"blobs": map}))
                .await
                .is_ok()
            {
                return Ok(());
            }
        }
        for (key, bytes) in items {
            self.put(id, &key, bytes).await?;
        }
        Ok(())
    }
}

async fn pin_promotion(
    b: &Broker<'_, Store>,
    env: &Env,
    source: &mut Option<RepoHydration>,
) -> Result<()> {
    if source
        .as_ref()
        .and_then(|h| h.commit.as_deref())
        .is_some_and(|v| !v.is_empty())
    {
        return Ok(());
    }
    let empty = RepoHydration::default();
    let hydration = source.as_ref().unwrap_or(&empty);
    if let Some(base) =
        super::base::Base::for_source(b.db, env, b.id, hydration, hydration.remote_url.as_deref())
            .await?
    {
        source.get_or_insert_with(Default::default).commit = Some(base.revision);
    }
    Ok(())
}

async fn promote(
    env: &Env,
    b: &Broker<'_, Store>,
    remote: &SandboxOwner<'_>,
    owner: Owner<'_>,
    attach: &ContainerAttachCtx<'_>,
) -> ContainerResult<u64> {
    let state = b.ensure_state()?;
    if state.owner_kind != "isolate" && state.owner_kind != owner.kind {
        return Err("owner fenced".into());
    }
    let Owner {
        kind,
        instance,
        info,
    } = owner;
    let Some(seed) = b.reserve(owner)? else {
        if let SandboxOwner::Container(env,db) = remote {
            let _: WorkspaceInfo = workspace_call(
                env,&db.sql(),
                b.id,
                "info",
                json!({"owner_do":b.db.owner_do,"epoch":info.epoch}),
            )
            .await?;
        }
        return Ok(info.epoch);
    };
    let epoch = seed.epoch;
    let mut hydration = attach
        .hydration
        .cloned()
        .or_else(|| load_repo_hydration(b.db, b.id));
    pin_promotion(b, env, &mut hydration).await?;
    let git = git_state(b)?;
    if let Some(required) = git["prerequisites"].as_array() {
        hydration.get_or_insert_with(Default::default).prerequisites =
            serde_json::from_value(json!(required)).map_err(err)?;
    }
    let target = ContainerAttachCtx {
        hydration: hydration.as_ref(),
        ..*attach
    };
    let overlay = match remote {
        SandboxOwner::Container(env,_) => hydrate_container_repo(b.db, env, b.id, &target).await?,
        SandboxOwner::Boat(ctx, _) => {
            hydrate_boat_repo(b.db, ctx, b.id, target.hydration, target.logical_id)
                .await
                .map_err(err)?
        }
    };
    let git = send_overlay(b, remote, &seed).await?;
    let body = json!({"owner_do":b.db.owner_do,"epoch":epoch,"seed_manifest":seed,"overlay":overlay,"deleted_files":b.deleted()?,"git":git});
    let attached: WorkspaceInfo = remote.call(b.id, "attach", body).await?;
    if attached.epoch != epoch {
        return Err("owner fenced".into());
    }
    b.activate(Owner {
        kind,
        instance,
        info: &attached,
    })?;
    Ok(epoch)
}

pub(crate) fn isolate_git(db: &Store, id: &str) -> Result<Option<(Value, bool)>> {
    let b = Broker { db, id };
    if b.ensure_state()?.owner_kind != "isolate" {
        return Ok(None);
    }
    let dirty=!db.query("SELECT path AS data FROM workspace_entries WHERE session_id=? UNION ALL SELECT path FROM workspace_deleted WHERE session_id=? LIMIT 1",&[id,id])?.is_empty();
    Ok(Some((git_state(&b)?, dirty)))
}

fn git_state(b: &Broker<'_, Store>) -> Result<Value> {
    b.db.query(
        "SELECT state AS data FROM workspace_git_state WHERE session_id=?",
        &[b.id],
    )?
    .pop()
    .map_or(Ok(Value::Null), |v| parse(&v))
}

async fn send_overlay(
    b: &Broker<'_, Store>,
    remote: &SandboxOwner<'_>,
    seed: &Manifest,
) -> ContainerResult<Value> {
    let git = git_state(b)?;
    let bundle = serde_json::from_value::<ManifestEntry>(git["bundle"].clone()).ok();
    let hashes = seed
        .entries
        .values()
        .chain(bundle.iter())
        .flat_map(keys)
        .collect::<std::collections::BTreeSet<_>>();
    let mut batch = Vec::new();
    let mut batch_bytes = 0usize;
    for key in hashes {
        let bytes = b.blob(key)?;
        if !batch.is_empty() && (batch.len() >= 64 || batch_bytes + bytes.len() > 512 * 1024) {
            remote.put_batch(b.id, std::mem::take(&mut batch)).await?;
            batch_bytes = 0;
        }
        batch_bytes += bytes.len();
        batch.push((key.clone(), bytes));
    }
    remote.put_batch(b.id, batch).await?;
    Ok(git)
}

pub(crate) async fn demote(db: &Store, env: &Env, ctx: &Context, id: &str) -> Result<()> {
    let b = Broker { db, id };
    let state = b.ensure_state()?;
    let remote = match state.owner_kind.as_str() {
        "container" => SandboxOwner::Container(env,db),
        "boat" => SandboxOwner::Boat(ctx, true),
        "isolate" => return Ok(()),
        _ => return Err("owner fenced".into()),
    };
    let epoch = state.epoch;
    let res: WorkspaceCommitRes = remote
        .call(
            id,
            "commit",
            json!({"epoch":epoch,"actor":"system","reason":"sleep"}),
        )
        .await?;
    b.replay(&remote, epoch, &res, None).await?;
    if b.status()?.mirror_seq != res.head_seq {
        return Err("incomplete workspace handoff".into());
    }
    let git: Value = remote
        .call(id, "fs/git_export", json!({"epoch":epoch}))
        .await?;
    if !git["bundle"].is_null() {
        let entry: ManifestEntry = serde_json::from_value(git["bundle"].clone()).map_err(err)?;
        if entry.size > 8 * 1024 * 1024 {
            return Err("git bundle exceeds 8 MiB".into());
        }
        let mut missing = Vec::new();
        for key in keys(&entry) {
            if !b.has_blob(key)? {
                missing.push(key.clone());
            }
        }
        for (key, data) in remote.get_batch(id, &missing).await? {
            b.put(&key, &data)?;
        }
    }
    if b.status()?.epoch != epoch {
        return Err("owner fenced".into());
    }
    db.query(
        "INSERT OR REPLACE INTO workspace_git_state VALUES(?,?)",
        &[id, &encode(&git)?],
    )?;
    if state.owner_kind == "boat" {
        let _:Value=remote.call(id,"retire",json!({"epoch":epoch,"head_seq":res.head_seq,"instance_id":state.owner_instance_id,"boot_id":state.boot_id})).await?;
    }
    b.demote(epoch)
}

pub(crate) async fn commit_container(
    db: &Store,
    env: &Env,
    id: &str,
    epoch: u64,
    out: &mut ExecResult,
) -> Result<()> {
    let b = Broker { db, id };
    if b.status()?.epoch != epoch {
        return Err("owner fenced".into());
    }
    let res: WorkspaceCommitRes = workspace_call(
        env,&db.sql(),
        id,
        "commit",
        json!({"epoch":epoch,"actor":"container","reason":"exec"}),
    )
    .await?;
    if b.status()?.epoch != epoch {
        return Err("owner fenced".into());
    }
    out.workspace_epoch = Some(epoch);
    out.workspace_head_seq = Some(res.head_seq);
    out.workspace_committed = false;
    db.query("UPDATE workspace_state SET head_seq=max(head_seq,CAST(? AS INTEGER)) WHERE session_id=? AND epoch=?",&[&res.head_seq.to_string(),id,&epoch.to_string()])?;
    b.replay(&SandboxOwner::Container(env,db), epoch, &res, Some(out))
        .await?;
    out.workspace_committed = true;
    Ok(())
}
fn broker_err(msg: impl Into<String>) -> nacho_kernel::KernelError {
    let msg = msg.into();
    let code = if is_fencing_error(&msg) {
        "workspace_conflict"
    } else {
        "workspace_owner"
    };
    nacho_kernel::KernelError::plugin(code, msg)
}
async fn hydrate_boat_repo(
    db: &Store,
    ctx: &Context,
    id: &str,
    hydration: Option<&RepoHydration>,
    logical_id: &str,
) -> std::result::Result<bool, nacho_kernel::KernelError> {
    let stored = load_repo_hydration(db, id);
    let effective = hydration.or(stored.as_ref());
    let bound = has_git_binding(db, id);
    if !has_repo_source(effective, bound) {
        return Ok(false);
    }
    let handle = mint_hydrate_handle(db, ctx, id, logical_id).await;
    let body = json!({
        "hydration": effective,
        "git_handle": handle,
        "logical_session_id": logical_id,
    });
    let res: std::result::Result<Value, nacho_kernel::KernelError> = SandboxOwner::Boat(ctx, false)
        .call(id, "hydrate_repo", body)
        .await
        .map_err(broker_err);
    if let Some(h) = handle.as_deref() {
        finish_hydrate_handle(ctx, h).await;
    }
    res?;
    Ok(true)
}

pub(crate) async fn prepare_boat(
    env: &Env,
    db: &Store,
    ctx: &Context,
    req: &mut ExecRequest,
) -> std::result::Result<(), nacho_kernel::KernelError> {
    let id = &req.session_id;
    let b = Broker { db, id };
    let state = b.ensure_state().map_err(broker_err)?;
    let remote = SandboxOwner::Boat(ctx, false);
    if state.owner_kind == "boat" && req.compute_tier.is_some() {
        let binding: Value = remote
            .call(id, "binding", json!({"compute_tier":req.compute_tier}))
            .await
            .map_err(broker_err)?;
        if binding["epoch"] != state.epoch
            || binding["instance_id"].as_str() != state.owner_instance_id.as_deref()
        {
            return Err(broker_err("owner fenced"));
        }
        if binding["resize"] == true {
            demote(db, env, ctx, id).await.map_err(broker_err)?;
        }
    }
    let ensured: Value = remote
        .call(id, "ensure", json!({"compute_tier":req.compute_tier}))
        .await
        .map_err(broker_err)?;
    let instance = ensured["instance_id"]
        .as_str()
        .ok_or_else(|| broker_err("Missing owner"))?;
    let info: WorkspaceInfo =
        serde_json::from_value(ensured.clone()).map_err(|e| broker_err(err(e)))?;
    let owner = Owner {
        kind: "boat",
        instance,
        info: &info,
    };
    let attach = ContainerAttachCtx {
        ctx: Some(ctx),
        hydration: req.hydration.as_ref(),
        logical_id: req.logical_session_id.as_deref().unwrap_or(id),
        boot_id: Some(&info.boot_id),
    };
    let epoch = promote(env, &b, &remote, owner, &attach)
        .await
        .map_err(broker_err)?;
    req.workspace_epoch = Some(epoch);
    req.workspace_head_seq = Some(b.status().map_err(broker_err)?.mirror_seq);
    Ok(())
}

pub(crate) async fn record_boat(
    db: &Store,
    ctx: &Context,
    id: &str,
    out: &mut ExecResult,
) -> Result<()> {
    let b = Broker { db, id };
    out.workspace_committed = false;
    let remote = SandboxOwner::Boat(ctx, false);
    let v: Value = remote.call(id, "binding", json!({})).await?;
    let instance = v["instance_id"].as_str().ok_or("missing instance")?;
    let info: WorkspaceInfo = serde_json::from_value(v.clone()).map_err(err)?;
    let s = b.ensure_state()?;
    if Some(info.epoch) != out.workspace_epoch || info.epoch < s.epoch {
        return Err("stale boat".into());
    }
    if info.epoch != s.epoch {
        return Err("owner fenced".into());
    }
    if s.epoch == info.epoch
        && (s.owner_kind != "boat" || s.owner_instance_id.as_deref() != Some(instance))
    {
        return Err("boat owner mismatch".into());
    }
    let res = WorkspaceCommitRes {
        head_seq: info.head_seq,
        commit: None,
        inline_blobs: out
            .file_changes
            .values()
            .map(|s| (hash(s.as_bytes()), s.as_bytes().to_vec()))
            .collect(),
    };
    b.db.query("UPDATE workspace_state SET head_seq=max(head_seq,CAST(? AS INTEGER)),boot_id=?,updated_at_ms=? WHERE session_id=? AND epoch=?",
    &[&info.head_seq.to_string(),&info.boot_id,&db.now().to_string(),id,&info.epoch.to_string()])?;
    b.replay(&remote, info.epoch, &res, Some(out)).await?;
    out.workspace_committed = true;
    Ok(())
}
pub(crate) async fn owner_file(
    db: &Store,
    target: (&Env, &Context),
    id: &str,
    q: &nacho_contracts::exec::ExecWorkspaceReq,
) -> std::result::Result<nacho_contracts::exec::ExecWorkspaceRes, nacho_kernel::KernelError> {
    let b = Broker { db, id };
    let s = b.status().map_err(broker_err)?;
    let remote = match s.owner_kind.as_str() {
        "boat" => SandboxOwner::Boat(target.1, false),
        "container" => SandboxOwner::Container(target.0,db),
        _ => return Err(broker_err("owner fenced")),
    };
    let (method, body) = files::request(q, s.epoch)?;
    let previous = if method == "fs/write" {
        let old: Value = remote
            .call(
                id,
                "fs/read",
                json!({"epoch":s.epoch,"path":q.path,"text_only":true}),
            )
            .await
            .map_err(broker_err)?;
        old["content"].as_str().unwrap_or_default().to_owned()
    } else {
        String::new()
    };
    let mut v: Value = remote.call(id, method, body).await.map_err(broker_err)?;
    if matches!(
        method,
        "fs/write" | "fs/edit" | "fs/delete" | "fs/apply_batch"
    ) && v["error_code"].is_null()
    {
        let res: WorkspaceCommitRes =
            serde_json::from_value(v["journal"].take()).map_err(|e| broker_err(err(e)))?;
        b.replay(&remote, s.epoch, &res, None)
            .await
            .map_err(broker_err)?;
    }
    files::response(q, v, &previous)
}

pub(crate) fn pull(
    db: &Store,
    id: &str,
    cursor: Option<(u64, u64)>,
    after: Option<&str>,
) -> Result<Option<Value>> {
    Broker { db, id }.delta(cursor, after)
}

pub(crate) async fn owner_bytes(db:&Store,
    env: &Env,
    ctx: &Context,
    req: &ReadFileReq,
    s: Status,
) -> std::result::Result<Payload, nacho_kernel::KernelError> {
    let remote = match s.owner_kind.as_str() {
        "boat" => SandboxOwner::Boat(ctx, false),
        "container" => SandboxOwner::Container(env,db),
        _ => return Err(broker_err("owner fenced")),
    };
    let data: WorkspaceFsReadRes = remote
        .call(
            &req.session_id,
            "fs/read",
            json!({"epoch":s.epoch,"path":req.path,"bounded":true}),
        )
        .await
        .map_err(broker_err)?;
    Payload::json(
        &json!({"size_bytes":data.bytes.len(),"bytes_base64":STANDARD.encode(data.bytes)}),
    )
}

pub(crate) fn workspace_for_vm(db: &Store, vm: &str) -> Result<Option<String>> {
    db.ensure_tables()?;
    Ok(db.query("SELECT session_id AS data FROM workspace_state WHERE owner_kind='boat' AND owner_instance_id=?",&[vm])?.pop())
}

use super::*;
use crate::container_cf::{workspace_blob, workspace_call};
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

pub(crate) struct Store {
    storage: SendWrapper<Storage>,
    tables_ready: Arc<AtomicBool>,
}

impl Store {
    pub(crate) fn new(storage: Storage) -> Self {
        Self {
            storage: SendWrapper::new(storage),
            tables_ready: Arc::new(AtomicBool::new(false)),
        }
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
        self.tables_ready.store(true, Ordering::Relaxed);
        Ok(())
    }
}
pub(crate) fn status(db: &Store, id: &str) -> Result<Status> {
    Broker { db, id }.ensure_state()
}

enum Remote<'a> {
    Container(&'a Env),
    Boat(&'a Context),
}
impl Remote<'_> {
    async fn call<T: DeserializeOwned>(
        &self,
        id: &str,
        method: &str,
        mut body: Value,
    ) -> Result<T> {
        match self {
            Self::Container(env) => workspace_call(env, id, method, body).await,
            Self::Boat(ctx) => {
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
                .map_err(err)
            }
        }
    }
    async fn get(&self, id: &str, key: &str) -> Result<Vec<u8>> {
        match self {
            Self::Container(env) => workspace_blob(env, id, key, None).await,
            Self::Boat(_) => {
                let v: Value = self.call(id, "blob/get", json!({"hash":key})).await?;
                serde_json::from_value(v["bytes"].clone()).map_err(err)
            }
        }
    }
}
fn keys(entry: &ManifestEntry) -> &[String] {
    if entry.kind == EntryKind::Dir {
        &[]
    } else if entry.chunks.is_empty() {
        std::slice::from_ref(&entry.hash)
    } else {
        &entry.chunks
    }
}
impl Broker<'_, Store> {
    async fn snapshot(&self, env: &Env) -> Result<()> {
        let Ok(bucket) = env.bucket("NACHO_STORAGE") else {
            return Ok(());
        };
        let s = self.status()?;
        let m = self.manifest()?;
        let base = format!("nacho/ws/{}", self.id);
        let mut hashes = std::collections::BTreeSet::new();
        if s.snapshot_seq == 0 {
            hashes.extend(m.entries.values().flat_map(keys).cloned());
        } else {
            let sql = "SELECT changes_json AS data FROM workspace_commits WHERE session_id=? AND epoch=? AND seq>? AND seq<=?";
            for row in self.db.query(
                sql,
                &[
                    self.id,
                    &s.epoch.to_string(),
                    &s.snapshot_seq.to_string(),
                    &m.seq.to_string(),
                ],
            )? {
                for e in parse::<Vec<WorkspaceChange>>(&row)?
                    .iter()
                    .filter_map(|c| c.entry.as_ref())
                {
                    hashes.extend(keys(e).iter().cloned());
                }
            }
        }
        for key in hashes {
            bucket
                .put(format!("{base}/blobs/{key}"), self.blob(&key)?)
                .execute()
                .await
                .map_err(err)?;
        }
        bucket
            .put(
                format!("{base}/manifests/{}-{}.json", m.epoch, m.seq),
                encode(&m)?,
            )
            .execute()
            .await
            .map_err(err)?;
        self.db.query("UPDATE workspace_state SET snapshot_seq=max(snapshot_seq,CAST(? AS INTEGER)) WHERE session_id=? AND epoch=?",&[&m.seq.to_string(),self.id,&m.epoch.to_string()])?;
        Ok(())
    }
    async fn replay(
        &self,
        remote: &Remote<'_>,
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
        for c in commits {
            if c.epoch != epoch {
                return Err("stale commit".into());
            }
            let mut blobs = Blobs::new();
            for change in &c.changes {
                if let Some(entry) = &change.entry {
                    for key in keys(entry) {
                        if !blobs.contains_key(key) {
                            let data = match res.inline_blobs.get(key) {
                                Some(data) => data.clone(),
                                None => remote.get(self.id, key).await?,
                            };
                            blobs.insert(key.clone(), data);
                        }
                    }
                }
                if let Some(out) = out.as_deref_mut() {
                    summarize(out, change, &blobs);
                }
            }
            self.apply_commit(&c, &blobs)?;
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

fn load_repo_hydration(db: &Store, id: &str) -> Option<RepoHydration> {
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
        .call_service(services::WORKSPACE_GIT, "mint_handle", Payload::json(&payload).ok()?)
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
        let _ = ctx.call_service(services::WORKSPACE_GIT, "finish_git", req).await;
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
) -> Result<bool> {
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
        "env": env_vars,
        "helper": helper,
    });
    let res: Result<Value> = workspace_call(env, id, "hydrate-repo", body).await;
    if let (Some(ctx), Some(h)) = (attach.ctx, handle.as_deref()) {
        finish_hydrate_handle(ctx, h).await;
    }
    Ok(res.ok().is_some_and(|v| v["hydrated"] == true))
}

pub(crate) async fn attach_container(
    db: &Store,
    env: &Env,
    id: &str,
    attach: &ContainerAttachCtx<'_>,
) -> Result<u64> {
    let b = Broker { db, id };
    let state = b.ensure_state()?;
    let info: WorkspaceInfo = workspace_call(env, id, "info", json!({})).await?;
    let already_bound = state.owner_kind == "container"
        && state.owner_instance_id.as_deref() == Some(id)
        && state.epoch == info.epoch
        && info.head_seq >= state.head_seq;
    let migration = info.epoch == 0 && info.head_seq > 0 && state.mirror_seq == 0;
    let hydrated = if !already_bound && !migration {
        hydrate_container_repo(db, env, id, attach).await?
    } else {
        false
    };
    let owner = Owner {
        kind: "container",
        instance: id,
        info: &info,
    };
    let Some(m) = b.reserve(owner)? else {
        return Ok(info.epoch);
    };
    let epoch = m.epoch;
    let seed = if migration {
        None
    } else {
        for key in m
            .entries
            .values()
            .flat_map(keys)
            .collect::<std::collections::BTreeSet<_>>()
        {
            workspace_blob(env, id, key, Some(b.blob(key)?)).await?;
        }
        Some(m)
    };
    if b.status()?.epoch != epoch {
        return Err("owner fenced".into());
    }
    let attached: WorkspaceInfo = workspace_call(
        env,
        id,
        "attach",
        json!({"epoch":epoch,"seed_manifest":seed,"overlay":hydrated}),
    )
    .await?;
    if attached.epoch != epoch || b.status()?.epoch != epoch {
        return Err("owner fenced".into());
    }
    b.activate(
        Owner {
            kind: "container",
            instance: id,
            info: &attached,
        },
        migration,
    )?;
    Ok(epoch)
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
        env,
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
    out.workspace_committed = true;
    if let Err(e) = b
        .replay(&Remote::Container(env), epoch, &res, Some(out))
        .await
    {
        if is_fencing_error(&e) {
            out.workspace_committed = false;
        }
        return Err(e);
    }
    if res.commit.is_some() || b.status()?.snapshot_seq < res.head_seq {
        b.snapshot(env).await?;
    }
    Ok(())
}
fn broker_err(msg: impl Into<String>) -> nacho_kernel::KernelError {
    nacho_kernel::KernelError::plugin("workspace_owner", msg.into())
}
async fn boat_call<T: DeserializeOwned>(
    ctx: &Context,
    id: &str,
    method: &str,
    mut body: Value,
) -> std::result::Result<T, nacho_kernel::KernelError> {
    body["session_id"] = json!(id);
    let op = format!("workspace_{}", method.replace('/', "_"));
    ctx.call_service("service.sandbox.boat", &op, Payload::json(&body)?)
        .await?
        .parse_json()
}
struct BoatSeedTarget<'a> {
    state: &'a Status,
    instance: &'a str,
    info: &'a WorkspaceInfo,
    legacy_hydrated: bool,
    supports_overlay: bool,
    hydration: Option<&'a RepoHydration>,
    logical_id: &'a str,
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
    let res: std::result::Result<Value, nacho_kernel::KernelError> =
        boat_call(ctx, id, "hydrate_repo", body).await;
    if let Some(h) = handle.as_deref() {
        finish_hydrate_handle(ctx, h).await;
    }
    Ok(res?["hydrated"] == true)
}

pub(crate) async fn prepare_boat(
    db: &Store,
    ctx: &Context,
    req: &mut ExecRequest,
) -> std::result::Result<(), nacho_kernel::KernelError> {
    let id = &req.session_id;
    let b = Broker { db, id };
    let state = b.ensure_state().map_err(broker_err)?;
    let binding: Value = boat_call(ctx, id, "binding", json!({})).await?;
    req.workspace_head_seq = Some(state.mirror_seq);
    if let Some(instance) = binding["instance_id"].as_str()
        && let Ok(info) = serde_json::from_value::<WorkspaceInfo>(binding.clone())
        && state.owner_kind == "boat"
        && state.owner_instance_id.as_deref() == Some(instance)
        && state.epoch == info.epoch
        && info.head_seq >= state.head_seq
    {
        req.workspace_epoch = Some(info.epoch);
        return Ok(());
    }
    if state.head_seq != state.mirror_seq {
        return Err(broker_err(
            "owner journal catch-up required before replacement",
        ));
    }
    let ensured: Value =
        boat_call(ctx, id, "ensure", json!({"compute_tier": req.compute_tier})).await?;
    let instance = ensured["instance_id"]
        .as_str()
        .ok_or_else(|| broker_err("Boat owner unavailable"))?;
    let info: WorkspaceInfo =
        serde_json::from_value(ensured.clone()).map_err(|e| broker_err(e.to_string()))?;
    let legacy_hydrated = ensured["legacy_hydrated"] == true;
    let supports_overlay = ensured["capabilities"]
        .as_array()
        .is_some_and(|caps| caps.iter().any(|c| c == "baseline_overlay_v1"));
    let logical_id = req
        .logical_session_id
        .as_deref()
        .unwrap_or(id);
    let epoch = seed_boat(
        &b,
        ctx,
        id,
        BoatSeedTarget {
            state: &state,
            instance,
            info: &info,
            legacy_hydrated,
            supports_overlay,
            hydration: req.hydration.as_ref(),
            logical_id,
        },
    )
    .await?;
    req.workspace_epoch = Some(epoch);
    Ok(())
}

async fn upload_boat_seed(
    b: &Broker<'_, Store>,
    ctx: &Context,
    id: &str,
    m: Manifest,
) -> std::result::Result<Manifest, nacho_kernel::KernelError> {
    for key in m
        .entries
        .values()
        .flat_map(keys)
        .collect::<std::collections::BTreeSet<_>>()
    {
        let data = b.blob(key).map_err(broker_err)?;
        let _: Value = boat_call(ctx, id, "blob/put", json!({"hash":key,"bytes":data})).await?;
    }
    Ok(m)
}

async fn seed_boat(
    b: &Broker<'_, Store>,
    ctx: &Context,
    id: &str,
    target: BoatSeedTarget<'_>,
) -> std::result::Result<u64, nacho_kernel::KernelError> {
    let already_bound = target.state.owner_kind == "boat"
        && target.state.owner_instance_id.as_deref() == Some(target.instance)
        && target.state.epoch == target.info.epoch
        && target.info.head_seq >= target.state.head_seq;
    let migration = target.legacy_hydrated
        && target.info.epoch == 0
        && target.state.mirror_seq == 0
        && target.state.epoch == 1
        && target.state.owner_kind == "isolate";
    let hydrated_before = if !already_bound && !migration && target.supports_overlay {
        hydrate_boat_repo(b.db, ctx, id, target.hydration, target.logical_id).await?
    } else {
        false
    };
    let owner = Owner {
        kind: "boat",
        instance: target.instance,
        info: target.info,
    };
    let Some(m) = b.reserve(owner).map_err(broker_err)? else {
        return Ok(target.info.epoch);
    };
    let epoch = m.epoch;
    let seed = if migration {
        None
    } else {
        Some(upload_boat_seed(b, ctx, id, m).await?)
    };
    if b.status().map_err(broker_err)?.epoch != epoch {
        return Err(broker_err("owner fenced"));
    }
    let attached: WorkspaceInfo = boat_call(
        ctx,
        id,
        "attach",
        json!({"epoch":epoch,"seed_manifest":seed,"overlay":hydrated_before}),
    )
    .await?;
    if attached.epoch != epoch || b.status().map_err(broker_err)?.epoch != epoch {
        return Err(broker_err("owner fenced"));
    }
    b.activate(
        Owner {
            kind: "boat",
            instance: target.instance,
            info: &attached,
        },
        migration,
    )
    .map_err(broker_err)?;
    if !migration && !target.supports_overlay {
        let _ = hydrate_boat_repo(b.db, ctx, id, target.hydration, target.logical_id).await?;
    }
    Ok(epoch)
}

pub(crate) async fn record_boat(
    db: &Store,
    env: &Env,
    ctx: &Context,
    id: &str,
    out: &mut ExecResult,
) -> Result<()> {
    let b = Broker { db, id };
    out.workspace_committed = false;
    let remote = Remote::Boat(ctx);
    let v: Value = remote.call(id, "binding", json!({})).await?;
    let instance = v["instance_id"].as_str().ok_or("missing instance")?;
    let info: WorkspaceInfo = serde_json::from_value(v.clone()).map_err(err)?;
    let s = b.ensure_state()?;
    if Some(info.epoch) != out.workspace_epoch || info.epoch < s.epoch {
        return Err("stale boat".into());
    }
    if info.epoch > s.epoch {
        b.adopt(Owner {
            kind: "boat",
            instance,
            info: &info,
        })?;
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
    out.workspace_committed = true;
    if let Err(e) = b.replay(&remote, info.epoch, &res, Some(out)).await {
        if is_fencing_error(&e) {
            out.workspace_committed = false;
        }
        return Err(e);
    }
    if b.status()?.snapshot_seq < info.head_seq {
        b.snapshot(env).await?;
    }
    Ok(())
}
pub(crate) async fn owner_file(
    db: &Store,
    target: (&Env, &Context),
    id: &str,
    q: &nacho_contracts::exec::ExecWorkspaceReq,
    device: Option<&str>,
) -> std::result::Result<nacho_contracts::exec::ExecWorkspaceRes, nacho_kernel::KernelError> {
    let b = Broker { db, id };
    let s = b.status().map_err(broker_err)?;
    let remote = match s.owner_kind.as_str() {
        "boat" => Remote::Boat(target.1),
        "container" => Remote::Container(target.0),
        _ => return Err(broker_err("owner fenced")),
    };
    let (method, mut body) = files::request(q, s.epoch)?;
    if let Some(device) = device {
        body["device"] = json!(device);
    }
    let previous = if method == "fs/write" {
        let ns = format!("vfs:{id}");
        let path = q.path.as_deref().unwrap_or_default();
        b.db.query(
            "SELECT value AS data FROM kv WHERE namespace=? AND key=?",
            &[&ns, path],
        )
        .map_err(broker_err)?
        .first()
        .map(|s| parse::<String>(s))
        .transpose()
        .map_err(broker_err)?
        .unwrap_or_default()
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

pub(crate) fn pull(db: &Store, id: &str, cursor: Option<(u64, u64)>) -> Result<Option<Value>> {
    Broker { db, id }.delta(cursor)
}

pub(crate) async fn owner_bytes(
    env: &Env,
    ctx: &Context,
    req: &ReadFileReq,
    s: Status,
) -> std::result::Result<Payload, nacho_kernel::KernelError> {
    let remote = match s.owner_kind.as_str() {
        "boat" => Remote::Boat(ctx),
        "container" => Remote::Container(env),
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

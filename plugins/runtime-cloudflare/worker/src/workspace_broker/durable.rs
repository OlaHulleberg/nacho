use super::*;
use crate::container_cf::{workspace_blob, workspace_call};
use nacho_contracts::exec::{ExecRequest, ExecResult};
use nacho_kernel::{Context, Payload};
use serde_json::{Value, json};
use worker::{Env, Storage, send::SendWrapper};

pub(crate) type Store = SendWrapper<Storage>;
impl Database for Store {
    fn query(&self, sql: &str, args: &[&str]) -> Result<Vec<String>> {
        #[derive(Deserialize)]
        struct Row {
            data: String,
        }
        let cursor = self
            .sql()
            .exec(sql, args.iter().map(|s| (*s).into()).collect::<Vec<_>>())
            .map_err(err)?;
        if !sql.starts_with("SELECT") {
            return Ok(vec![]);
        }
        let rows: Vec<Row> = cursor.to_array().map_err(err)?;
        Ok(rows.into_iter().map(|r| r.data).collect())
    }
    fn atomic<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T> {
        self.transaction_sync(|| f().map_err(worker::Error::RustError))
            .map_err(err)
    }
    fn now(&self) -> u64 {
        js_sys::Date::now() as u64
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
        out: &mut ExecResult,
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
                summarize(out, change, &blobs);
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

pub(crate) async fn attach_container(db: &Store, env: &Env, id: &str, adopt: bool) -> Result<u64> {
    let b = Broker { db, id };
    let info: WorkspaceInfo = workspace_call(env, id, "info", json!({})).await?;
    let owner = Owner {
        kind: "container",
        instance: id,
        info: &info,
    };
    let Some(m) = b.attach_owner(owner)? else {
        return Ok(info.epoch);
    };
    let epoch = m.epoch;
    let migration = adopt && info.epoch == 0 && m.seq == 0;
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
        json!({"epoch":epoch,"seed_manifest":seed}),
    )
    .await?;
    if attached.epoch != epoch || b.status()?.epoch != epoch {
        return Err("owner fenced".into());
    }
    if migration {
        b.adopt(Owner {
            kind: "container",
            instance: id,
            info: &attached,
        })?;
    }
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
    let res: WorkspaceCommitRes = workspace_call(
        env,
        id,
        "commit",
        json!({"epoch":epoch,"actor":"container","reason":"exec"}),
    )
    .await?;
    out.workspace_epoch = Some(epoch);
    out.workspace_head_seq = Some(res.head_seq);
    out.workspace_committed = true;
    b.replay(&Remote::Container(env), epoch, &res, out).await?;
    if res.commit.is_some() || b.status()?.snapshot_seq < res.head_seq {
        b.snapshot(env).await?;
    }
    Ok(())
}
pub(crate) async fn prepare_boat(db: &Store, ctx: &Context, req: &mut ExecRequest) -> Result<()> {
    let id = &req.session_id;
    let b = Broker { db, id };
    let state = b.ensure_state()?;
    let remote = Remote::Boat(ctx);
    let binding: Value = remote.call(id, "binding", json!({})).await?;
    req.workspace_head_seq = Some(state.mirror_seq);
    let Some(instance) = binding["instance_id"].as_str() else {
        req.workspace_epoch = Some(state.epoch + 1);
        return Ok(());
    };
    let info: WorkspaceInfo = serde_json::from_value(binding.clone()).map_err(err)?;
    if state.owner_kind == "boat"
        && state.owner_instance_id.as_deref() == Some(instance)
        && state.epoch == info.epoch
    {
        req.workspace_epoch = Some(info.epoch);
        return Ok(());
    }
    let owner = Owner {
        kind: "boat",
        instance,
        info: &info,
    };
    if let Some(m) = b.attach_owner(owner)? {
        for key in m
            .entries
            .values()
            .flat_map(keys)
            .collect::<std::collections::BTreeSet<_>>()
        {
            let _: Value = remote
                .call(id, "blob/put", json!({"hash":key,"bytes":b.blob(key)?}))
                .await?;
        }
        let _: WorkspaceInfo = remote
            .call(id, "attach", json!({"epoch":m.epoch,"seed_manifest":m}))
            .await?;
        req.workspace_epoch = Some(m.epoch);
    }
    Ok(())
}

pub(crate) async fn record_boat(
    db: &Store,
    env: &Env,
    ctx: &Context,
    id: &str,
    out: &mut ExecResult,
) -> Result<()> {
    let b = Broker { db, id };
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
    b.replay(&remote, info.epoch, &res, out).await?;
    if b.status()?.snapshot_seq < info.head_seq {
        b.snapshot(env).await?;
    }
    Ok(())
}
pub(crate) fn legacy_files(db: &Store, id: &str) -> Result<BTreeMap<String, String>> {
    let mut files = BTreeMap::new();
    for row in db.query(
        "SELECT json_array(key,value) AS data FROM kv WHERE namespace=?",
        &[&format!("vfs:{id}")],
    )? {
        let (key, value): (String, String) = parse(&row)?;
        files.insert(key, parse(&value)?);
    }
    Ok(files)
}

pub(crate) fn reclaim_isolate(db: &Store, id: &str) -> Result<()> {
    Broker { db, id }.reclaim_isolate()
}

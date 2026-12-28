use super::base::Base;
use super::*;
use crate::workspace_ops as ops;
use nacho_contracts::exec::{ExecWorkspaceReq, ExecWorkspaceRes};
use nacho_kernel::{Context, KernelError};
use worker::Env;

type Reply<T> = std::result::Result<T, KernelError>;
const READ_LIMIT: usize = 8 * 1024 * 1024;

fn failure(message: impl Into<String>) -> KernelError {
    KernelError::plugin("workspace", message.into())
}

pub(crate) fn unsupported_text(e: &KernelError) -> bool {
    matches!(e,KernelError::Plugin{code,message} if code=="binary_file" || code=="workspace_limit" || message=="file too large" || message=="Git blob exceeds isolate budget")
}

pub(crate) fn canonical(path: &str) -> Reply<String> {
    normalize_workspace_path(path)
        .filter(|v| !v.split('/').any(|s| s == ".git"))
        .map(str::to_owned)
        .ok_or_else(|| KernelError::plugin("invalid_path", path))
}

pub(crate) fn normalize(q: &mut ExecWorkspaceReq) -> Reply<()> {
    if let Some(path) = &mut q.path {
        *path = canonical(path)?;
    }
    for path in q.paths.iter_mut().chain(&mut q.deleted_files) {
        *path = canonical(path)?;
    }
    if !q.prefix.is_empty() {
        let raw = q.prefix.trim_end_matches('/');
        q.prefix = if matches!(raw, "." | "/workspace" | "/home/user/workspace" | "") {
            String::new()
        } else {
            canonical(raw)? + if q.prefix.ends_with('/') { "/" } else { "" }
        };
    }
    q.files = std::mem::take(&mut q.files)
        .into_iter()
        .map(|(k, v)| Ok((canonical(&k)?, v)))
        .collect::<Reply<_>>()?;
    q.expected_hashes = std::mem::take(&mut q.expected_hashes)
        .into_iter()
        .map(|(k, v)| Ok((canonical(&k)?, v)))
        .collect::<Reply<_>>()?;
    Ok(())
}

pub(crate) struct View<'a> {
    broker: Broker<'a, Store>,
    base: Option<Base<'a>>,
    remote: Option<(&'a Env, &'a Context)>,
}

impl<'a> View<'a> {
    pub(crate) async fn open(
        db: &'a Store,
        env: &'a Env,
        ctx: &'a Context,
        id: &'a str,
    ) -> Reply<Self> {
        let broker = Broker { db, id };
        let remote =
            (broker.ensure_state().map_err(failure)?.owner_kind != "isolate").then_some((env, ctx));
        let base = if remote.is_none() {
            Base::open(db, env, id).await.map_err(failure)?
        } else {
            None
        };
        Ok(Self {
            broker,
            base,
            remote,
        })
    }

    pub(crate) async fn check_create(&self, path: &str) -> Reply<()> {
        let prefix = format!("{path}/");
        let entries = self.broker.manifest().map_err(failure)?.entries;
        if entries.iter().any(|(k, e)| {
            k == path
                || k.starts_with(&prefix)
                || (e.kind != EntryKind::Dir
                    && path.strip_prefix(k).is_some_and(|s| s.starts_with('/')))
        }) || self.sizes().await?.keys().any(|k| {
            k == path
                || k.starts_with(&prefix)
                || path.strip_prefix(k).is_some_and(|s| s.starts_with('/'))
        }) {
            return Err(KernelError::plugin(
                "workspace_conflict",
                "Destination already exists",
            ));
        }
        Ok(())
    }

    fn save(&self, path: &str, text: &str) -> Reply<()> {
        let b = &self.broker;
        let mode = self.base.as_ref().and_then(|base| base.mode(path));
        b.db.atomic(|| b.write_bytes(path, text.as_bytes(), mode))
            .map_err(failure)
    }

    async fn single(&self, q: &ExecWorkspaceReq) -> Reply<ExecWorkspaceRes> {
        let b = &self.broker;
        if let Some(target) = self.remote {
            return owner_file(b.db, target, b.id, q, None).await;
        }
        let path = q.path.as_deref().unwrap_or_default();
        if q.op == "delete_file" {
            b.db.atomic(|| b.delete(path)).map_err(failure)?;
            return Ok(Default::default());
        }
        let value = if matches!(q.op.as_str(), "read_file" | "edit_file") {
            self.read(path).await?
        } else {
            None
        };
        match q.op.as_str() {
            "stat" => {
                let mut out = ExecWorkspaceRes::default();
                if let Some(size) = self.sizes().await?.get(path) {
                    out.file_sizes.insert(path.into(), *size);
                }
                Ok(out)
            }
            "read_file" => {
                ops::read_file_response(path, value.as_deref(), q.start_line, q.end_line)
            }
            "write_file" => {
                let text = q.content.as_deref().unwrap_or_default();
                if let Some(base) = &self.base {
                    base.tree().await.map_err(failure)?;
                }
                let result = ops::write_file_response(path, "", text)?;
                self.save(path, text)?;
                Ok(result)
            }
            "edit_file" => {
                let current = value
                    .as_deref()
                    .ok_or_else(|| KernelError::plugin("file_not_found", path))?;
                let result = ops::edit_file_response(
                    path,
                    current,
                    q.old_text.as_deref().unwrap_or_default(),
                    q.new_text.as_deref().unwrap_or_default(),
                )?;
                if let Some(text) = &result.content {
                    self.save(path, text)?;
                }
                Ok(result)
            }
            other => Err(KernelError::plugin("unknown_method", other)),
        }
    }

    pub(crate) async fn bytes(&self, path: &str) -> Reply<Option<Vec<u8>>> {
        let b = &self.broker;
        if let Some(e) = b.lookup(path).map_err(failure)? {
            if e.kind != EntryKind::File {
                return Ok(None);
            }
            if e.size > READ_LIMIT as u64 {
                return Err(failure("file too large"));
            }
            let mut bytes = Vec::new();
            for key in super::durable::keys(&e) {
                bytes.extend(b.blob(key).map_err(failure)?);
            }
            return Ok(Some(bytes));
        }
        if let Some(base) = &self.base
            && b.db
                .query(
                    "SELECT path AS data FROM workspace_deleted WHERE session_id=? AND path=?",
                    &[b.id, path],
                )
                .map_err(failure)?
                .is_empty()
        {
            return base.read(path).await.map_err(failure);
        }
        Ok(None)
    }

    pub(crate) async fn read(&self, path: &str) -> Reply<Option<String>> {
        if let Some(target) = self.remote {
            let q = ExecWorkspaceReq {
                op: "read_file".into(),
                path: Some(path.into()),
                ..Default::default()
            };
            return Ok(owner_file(self.broker.db, target, self.broker.id, &q, None)
                .await?
                .content);
        }
        self.bytes(path)
            .await?
            .map(|v| {
                if v.contains(&0) {
                    Err(())
                } else {
                    String::from_utf8(v).map_err(|_| ())
                }
            })
            .transpose()
            .map_err(|_| KernelError::plugin("binary_file", path))
    }

    pub(crate) async fn sizes(&self) -> Reply<BTreeMap<String, usize>> {
        let b = &self.broker;
        if let Some(target) = self.remote {
            let q = ExecWorkspaceReq {
                op: "list_files".into(),
                ..Default::default()
            };
            return Ok(owner_file(b.db, target, b.id, &q, None).await?.file_sizes);
        }
        let mut sizes = if let Some(base) = &self.base {
            base.sizes().await.map_err(failure)?
        } else {
            BTreeMap::new()
        };
        for path in b.deleted().map_err(failure)? {
            sizes.remove(&path);
        }
        for (path, e) in b.manifest().map_err(failure)?.entries {
            sizes.remove(&path);
            if e.kind == EntryKind::File {
                sizes.insert(path, e.size as usize);
            }
        }
        Ok(sizes)
    }

    async fn batch(&self, q: &ExecWorkspaceReq) -> Reply<ExecWorkspaceRes> {
        let b = &self.broker;
        let mut out = ExecWorkspaceRes::default();
        for path in q.files.keys().chain(&q.deleted_files) {
            if let Some(expected) = q.expected_hashes.get(path) {
                let current = self.read(path).await?;
                let action = ops::commit_action(
                    current.as_deref(),
                    q.files.get(path).map(String::as_str),
                    expected.as_deref(),
                );
                if action == ops::CommitAction::Conflict {
                    continue;
                }
            }
            if q.files.contains_key(path) {
                out.modified.push(path.clone());
            } else {
                out.deleted.push(path.clone());
            }
        }
        if let Some(target) = self.remote {
            let mut filtered = q.clone();
            filtered.files.retain(|k, _| out.modified.contains(k));
            filtered.deleted_files.clone_from(&out.deleted);
            return owner_file(b.db, target, b.id, &filtered, None).await;
        }
        if let Some(base) = &self.base
            && !out.modified.is_empty()
        {
            base.tree().await.map_err(failure)?;
        }
        b.db.atomic(|| {
            for path in &out.modified {
                b.write_bytes(
                    path,
                    q.files[path].as_bytes(),
                    self.base.as_ref().and_then(|base| base.mode(path)),
                )?;
            }
            for path in &out.deleted {
                b.delete(path)?;
            }
            Ok(())
        })
        .map_err(failure)?;
        Ok(out)
    }

    async fn collect(&self, paths: Vec<String>, op: &str) -> Reply<ExecWorkspaceRes> {
        let mut out = ExecWorkspaceRes::default();
        let mut bytes = 0;
        for path in paths {
            let text = match self.read(&path).await {
                Ok(Some(text)) => text,
                Ok(None) => continue,
                Err(e) if op != "read_files" && unsupported_text(&e) => continue,
                Err(e) => return Err(e),
            };
            bytes += text.len() + path.len();
            if bytes > READ_LIMIT {
                return Err(failure(
                    "Workspace response exceeds 8 MiB; request fewer paths",
                ));
            }
            if op == "fingerprints" {
                out.fingerprints.insert(
                    path,
                    FileFingerprint {
                        sha256: ops::sha256_hex(&text),
                        size: text.len(),
                    },
                );
            } else {
                out.files.insert(path, text);
            }
        }
        Ok(out)
    }

    pub(crate) async fn dispatch(&self, q: &ExecWorkspaceReq) -> Reply<ExecWorkspaceRes> {
        match q.op.as_str() {
            "commit" => self.batch(q).await,
            "read_files" => self.collect(q.paths.clone(), &q.op).await,
            "list_files" => Ok(ops::list_files_response(
                self.sizes().await?.into_keys().collect(),
                &q.prefix,
            )),
            "file_sizes" | "file_sizes_uncached" => ops::file_sizes_response(self.sizes().await?),
            "snapshot" | "fingerprints" => {
                self.collect(self.sizes().await?.into_keys().collect(), &q.op)
                    .await
            }
            _ => self.single(q).await,
        }
    }
}

pub(crate) fn import_bytes(db: &Store, id: &str, path: &str, bytes: &[u8]) -> Result<()> {
    let broker = Broker { db, id };
    db.atomic(|| broker.write_bytes(path, bytes, None))
}

pub(crate) async fn upload_modes(
    db: &Store,
    env: &Env,
    id: &str,
    body: &crate::workspace::Commit,
) -> Reply<BTreeMap<String, u32>> {
    if body.manifest.files.is_empty() {
        return Ok(BTreeMap::new());
    }
    let fallback = body
        .hydration
        .is_none()
        .then(|| load_repo_hydration(db, id))
        .flatten();
    let empty = Default::default();
    let hydration = body
        .hydration
        .as_ref()
        .or(fallback.as_ref())
        .unwrap_or(&empty);
    let base = Base::for_source(db, env, id, hydration, body.origin.as_deref())
        .await
        .map_err(failure)?;
    match base {
        Some(base) => base.modes(&body.manifest.files).await.map_err(failure),
        None => Ok(BTreeMap::new()),
    }
}

pub(crate) fn upload(
    db: &Store,
    id: &str,
    files: &BTreeMap<String, String>,
    next: &crate::workspace::Receipt,
    modes: &BTreeMap<String, u32>,
) -> Result<()> {
    let b = Broker { db, id };
    for (path, text) in files {
        if let Some(mode) = next.files.get(path).and_then(|stamp| stamp.mode) {
            b.write_mode(path, text.as_bytes(), mode & 0o777)?;
        } else {
            b.write_bytes(path, text.as_bytes(), modes.get(path).copied())?;
        }
    }
    for path in &next.deleted_files {
        b.delete(path)?;
    }
    Ok(())
}

pub(crate) fn overlay_text(db: &Store, id: &str, path: &str) -> Result<Option<String>> {
    let b = Broker { db, id };
    let Some(e) = b.lookup(path)? else {
        return Ok(None);
    };
    if e.kind != EntryKind::File || !e.chunks.is_empty() {
        return Ok(None);
    }
    Ok(String::from_utf8(b.blob(&e.hash)?).ok())
}

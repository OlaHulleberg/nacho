use super::hydration::collect_git_hydration;
use super::{
    CloudflareConfig, Host, HostError, NAMESPACE, get_json, is_syncable_path, join_all, post_json,
    read_local_file, run_git_with_limit, store, worker_endpoint,
};
use crate::api::{auth_headers, http_status_error};
use crate::host::{call_json, encode, join2};
use crate::workspace::{
    Ack, Batch, Commit, Files, Receipt, Stamp, normalize_github_origin, valid_path,
};
use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::projects::{GetSessionProjectReq, ProjectInfo};
use nacho_contracts::protocol::ParallelCall;
use nacho_contracts::services;
use nacho_contracts::storage::KvListRes;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

const MAX_TOTAL_FILES: usize = 10_000;
const MAX_TOTAL_BYTES: usize = 64 * 1024 * 1024;
const MAX_SINGLE_FILE_BYTES: usize = 1_536 * 1024;
const MAX_INVENTORY_BYTES: usize = 2 * 1024 * 1024;
const MAX_ROW_BYTES: usize = 2 * 1024 * 1024;
const ROW_OVERHEAD: usize = 1024;
const BATCH_MAX_FILES: usize = 300;
const BATCH_MAX_BYTES: usize = 2 * 1024 * 1024;
const READ_CONCURRENCY: usize = 64;
const BATCH_UPLOAD_CONCURRENCY: usize = 4;

fn failure(message: impl Into<String>) -> HostError {
    HostError::new("workspace_sync", message)
}

pub(super) fn key(config: &CloudflareConfig, session: &str) -> String {
    format!(
        "workspace_receipt:{}:{session}",
        config.worker_url.trim_end_matches('/')
    )
}

fn initialized_key(config: &CloudflareConfig, session: &str) -> String {
    format!(
        "workspace_sync_initialized:{}:{session}",
        config.worker_url.trim_end_matches('/')
    )
}

pub(crate) async fn migrate_initialized_markers<H: Host>(host: &H) -> Result<(), HostError> {
    let list: KvListRes = call_json(
        host,
        services::STORAGE,
        "kv_list",
        &serde_json::json!({
            "namespace": NAMESPACE,
            "prefix": "workspace_receipt:"
        }),
    )
    .await?;
    for entry in list.entries {
        let Some(suffix) = entry.key.strip_prefix("workspace_receipt:") else {
            continue;
        };
        let has_revision = entry
            .value
            .get("revision")
            .and_then(Value::as_str)
            .is_some_and(|revision| !revision.is_empty());
        if !has_revision {
            continue;
        }
        let marker = format!("workspace_sync_initialized:{suffix}");
        store::put(host, NAMESPACE, &marker, &true).await?;
    }
    Ok(())
}

struct RemoteHead {
    owner: bool,
    receipt: Option<Receipt>,
    pending: Option<Ack>,
    origin: Option<String>,
    hydration: Option<nacho_contracts::exec::RepoHydration>,
}

async fn head<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    session: &str,
) -> Result<RemoteHead, HostError> {
    let url = worker_endpoint(config, session, "workspace/manifest");
    let head: Value = get_json(host, config, &url).await?;
    let receipt: Option<Receipt> = serde_json::from_value(
        head.get("committed")
            .cloned()
            .ok_or_else(|| failure("Missing workspace receipt"))?,
    )
    .map_err(|e| failure(e.to_string()))?;
    let pending =
        serde_json::from_value(head["pending"].clone()).map_err(|e| failure(e.to_string()))?;
    let origin = head
        .get("origin")
        .and_then(Value::as_str)
        .and_then(normalize_github_origin);
    let hydration = head
        .get("hydration")
        .cloned()
        .filter(|value| !value.is_null())
        .and_then(|value| serde_json::from_value(value).ok());
    Ok(RemoteHead {
        owner: matches!(
            head["owner"]["owner_kind"].as_str(),
            Some("boat" | "container")
        ),
        receipt,
        pending,
        origin,
        hydration,
    })
}

async fn bound_project<H: Host>(host: &H, session: &str) -> Result<Option<ProjectInfo>, HostError> {
    let request = GetSessionProjectReq {
        session_id: session.to_owned(),
    };
    match call_json::<_, _, nacho_contracts::projects::SessionProjectRes>(
        host,
        services::PROJECTS,
        "get_bound_session_project",
        &request,
    )
    .await
    {
        Ok(res) => Ok(res.project),
        Err(error)
            if matches!(
                error.code.as_str(),
                "service_not_found" | "unknown_service" | "unknown_method" | "kernel" | "unknown"
            ) =>
        {
            Ok(super::active_project(host, session).await)
        }
        Err(error) => Err(error),
    }
}

fn missing_local_workspace(error: &HostError) -> bool {
    let msg = error.message.to_ascii_lowercase();
    msg.contains("workspace directory not found")
        || msg.contains("no such file or directory")
        || msg.contains("cannot find the path specified")
}

pub(super) fn baseline_key(config: &CloudflareConfig, session: &str) -> String {
    format!("baseline:{}", key(config, session))
}

pub(super) async fn baseline(
    host: &impl Host,
    config: &CloudflareConfig,
    session: &str,
) -> Result<Option<Receipt>, HostError> {
    if let Some(state) = store::get(host, NAMESPACE, &baseline_key(config, session)).await? {
        return Ok(Some(state));
    }
    store::get(host, NAMESPACE, &key(config, session)).await
}

fn rebase(metadata: &mut BTreeMap<String, Stamp>, local: Option<&Receipt>, remote: &Receipt) {
    for (path, stamp) in &remote.files {
        if metadata.get(path) == local.and_then(|base| base.files.get(path)) {
            metadata.insert(path.clone(), stamp.clone());
        }
    }
    metadata.retain(|path, stamp| {
        remote.files.contains_key(path)
            || local.and_then(|base| base.files.get(path)) != Some(stamp)
    });
}

struct SnapshotUpload {
    files: Files,
    metadata: BTreeMap<String, Stamp>,
    head: RemoteHead,
    hydration: Option<nacho_contracts::exec::RepoHydration>,
    origin: Option<String>,
}

struct Uploader<'a, H> {
    host: &'a H,
    config: &'a CloudflareConfig,
    session: &'a str,
    project: &'a ProjectInfo,
}

impl<'a, H: Host> Uploader<'a, H> {
    async fn sync(&self, local: Option<Receipt>) -> Result<(), HostError> {
        for attempt in 0..2 {
            match self.sync_once(local.as_ref()).await {
                Ok(()) => return Ok(()),
                Err(err)
                    if attempt == 0
                        && err.code == "workspace_conflict"
                        && err.message != "Workspace project changed" =>
                {
                    continue;
                }
                Err(err) => return Err(err),
            }
        }
        Ok(())
    }

    async fn sync_once(&self, local: Option<&Receipt>) -> Result<(), HostError> {
        let (head_res, snap_res) = join2(
            head(self.host, self.config, self.session),
            snapshot(self.host, &self.project.root_path, self.session),
        )
        .await;
        let Snapshot {
            files,
            skipped,
            metadata,
        } = match snap_res {
            Ok(snap) => snap,
            Err(err) if missing_local_workspace(&err) => return Ok(()),
            Err(err) => return Err(err),
        };
        let mut head = head_res?;
        self.upload_base(&mut head, local)?;
        let mut metadata = snapshot_stamps(
            metadata,
            skipped,
            head.receipt
                .as_ref()
                .filter(|receipt| receipt.project == self.project.id),
        );
        let hydration = collect_git_hydration(self.host, self.project).await;
        let origin = expected_origin(self.project, hydration.as_ref());
        let baseline = Receipt {
            project: self.project.id.clone(),
            files: metadata.clone(),
            ..Default::default()
        };
        if let Some(remote) = &head.receipt {
            if remote.project != self.project.id {
                return Err(HostError::new(
                    "workspace_conflict",
                    "Workspace project changed",
                ));
            }
            if !head.owner {
                rebase(&mut metadata, local, remote);
            }
            if remote.files == metadata
                && !remote.revision.is_empty()
                && metadata_matches(&head, origin.as_deref(), hydration.as_ref())
            {
                return self.save_baseline(&baseline).await;
            }
        }
        let previous = head.receipt.clone();
        let upload = SnapshotUpload {
            files,
            metadata,
            head,
            hydration,
            origin,
        };
        self.publish_snapshot(previous, upload).await?;
        self.save_baseline(&baseline).await
    }
    fn upload_base(&self, head: &mut RemoteHead, local: Option<&Receipt>) -> Result<(), HostError> {
        if head.owner {
            let mut base = local.cloned().unwrap_or_default();
            if !base.project.is_empty() && base.project != self.project.id {
                return Err(HostError::new(
                    "workspace_conflict",
                    "Workspace project changed",
                ));
            }
            base.project = self.project.id.clone();
            base.revision = head
                .receipt
                .as_ref()
                .map(|r| r.revision.clone())
                .unwrap_or_default();
            head.receipt = Some(base);
        }
        Ok(())
    }
    async fn save_baseline(&self, baseline: &Receipt) -> Result<(), HostError> {
        store::put(
            self.host,
            NAMESPACE,
            &baseline_key(self.config, self.session),
            baseline,
        )
        .await
    }

    async fn publish_snapshot(
        &self,
        local: Option<Receipt>,
        upload: SnapshotUpload,
    ) -> Result<(), HostError> {
        let old = local.unwrap_or_default();
        let SnapshotUpload {
            files,
            metadata,
            head,
            hydration,
            origin,
        } = upload;
        let deleted_files =
            verified_deletions(self.host, &self.project.root_path, &old, &metadata).await?;
        let pending = head.pending;
        let manifest = Receipt {
            parent: old.revision.clone(),
            project: self.project.id.clone(),
            files: metadata,
            deleted_files,
            ..Receipt::default()
        };
        let mut commit = Commit {
            upload_paths: head.owner.then(|| {
                manifest
                    .files
                    .iter()
                    .filter(|(p, v)| old.files.get(*p) != Some(*v))
                    .map(|(p, _)| p.clone())
                    .collect()
            }),
            manifest,
            hydration,
            origin,
        };
        commit.manifest.revision = commit
            .revision(self.session)
            .map_err(|e| failure(e.to_string()))?;
        validate_receipt(&commit.manifest, self.session)?;
        let changed = missing(files, &old.files, pending, &commit.manifest);
        let batches = batches(changed, &commit.manifest.revision)?;
        publish(self.host, self.config, self.session, batches, commit).await
    }
}

fn expected_origin(
    project: &ProjectInfo,
    hydration: Option<&nacho_contracts::exec::RepoHydration>,
) -> Option<String> {
    project
        .remote_url
        .as_deref()
        .and_then(normalize_github_origin)
        .or_else(|| {
            hydration
                .and_then(|value| value.remote_url.as_deref())
                .and_then(normalize_github_origin)
        })
}

fn metadata_matches(
    head: &RemoteHead,
    origin: Option<&str>,
    hydration: Option<&nacho_contracts::exec::RepoHydration>,
) -> bool {
    head.origin.as_deref() == origin
        && head
            .hydration
            .as_ref()
            .map(|value| (value.branch.as_deref(), value.commit.as_deref()))
            == hydration.map(|value| (value.branch.as_deref(), value.commit.as_deref()))
}

pub(crate) async fn sync_project_workspace<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    session: &str,
) -> Result<(), HostError> {
    let initialized = initialized_key(config, session);
    let local = baseline(host, config, session).await?;
    let initialized_before = store::get::<bool, _>(host, NAMESPACE, &initialized)
        .await?
        .unwrap_or(false);
    let Some(project) = bound_project(host, session).await? else {
        return Ok(());
    };
    if project.root_path.trim().is_empty() {
        if initialized_before {
            return Ok(());
        }
        publish_remote_only(host, config, session, &project).await?;
    } else {
        let uploader = Uploader {
            host,
            config,
            session,
            project: &project,
        };
        uploader.sync(local).await?;
    }
    store::put(host, NAMESPACE, &initialized, &true).await
}

fn remote_workspace_exists(head: &RemoteHead) -> bool {
    head.owner
        || head
            .receipt
            .as_ref()
            .is_some_and(|current| !current.revision.is_empty())
}

fn workspace_unavailable_error() -> HostError {
    HostError::new(
        "workspace_unavailable",
        "This workspace is only available on another device, or its remote is not a GitHub repository. Add a local folder or a GitHub repository workspace.",
    )
}

async fn publish_remote_only<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    session: &str,
    project: &ProjectInfo,
) -> Result<(), HostError> {
    let origin = project
        .remote_url
        .as_deref()
        .and_then(normalize_github_origin);
    let head = match head(host, config, session).await {
        Ok(head) if remote_workspace_exists(&head) => return Ok(()),
        Ok(head) => head,
        Err(_) if origin.is_none() => return Err(workspace_unavailable_error()),
        Err(error) => return Err(error),
    };
    let Some(origin) = origin else {
        return Err(workspace_unavailable_error());
    };
    let parent = head
        .receipt
        .map(|receipt| receipt.revision)
        .unwrap_or_default();
    let hydration = Some(nacho_contracts::exec::RepoHydration {
        remote_url: Some(origin.clone()),
        branch: project.git_branch.clone(),
        commit: None,
        ..Default::default()
    });
    let manifest = Receipt {
        parent,
        project: project.id.clone(),
        files: BTreeMap::new(),
        deleted_files: BTreeSet::new(),
        ..Receipt::default()
    };
    let mut commit = Commit {
        upload_paths: None,
        manifest,
        hydration,
        origin: Some(origin),
    };
    commit.manifest.revision = commit
        .revision(session)
        .map_err(|e| failure(e.to_string()))?;
    validate_receipt(&commit.manifest, session)?;
    match publish(host, config, session, Vec::new(), commit).await {
        Ok(()) => Ok(()),
        Err(error) if error.code == "workspace_conflict" => Ok(()),
        Err(error) => Err(error),
    }
}

async fn verified_deletions<H: Host>(
    host: &H,
    root: &str,
    old: &Receipt,
    metadata: &BTreeMap<String, Stamp>,
) -> Result<BTreeSet<String>, HostError> {
    let deleted_files: BTreeSet<String> = old
        .files
        .keys()
        .filter(|p| !metadata.contains_key(*p))
        .cloned()
        .collect();
    for path in &deleted_files {
        if super::pull::current(host, root, path).await?.is_some() {
            return Err(failure(format!(
                "Refusing to delete a file omitted from inventory: {path}"
            )));
        }
    }
    Ok(deleted_files)
}

fn snapshot_stamps(
    mut metadata: BTreeMap<String, Stamp>,
    skipped: BTreeSet<String>,
    remote: Option<&Receipt>,
) -> BTreeMap<String, Stamp> {
    if let Some(old) = remote {
        for path in skipped {
            if let Some(stamp) = old.files.get(&path) {
                metadata.insert(path, stamp.clone());
            }
        }
    }
    metadata
}

fn missing<'a>(
    files: Files,
    old: &'a BTreeMap<String, Stamp>,
    pending: Option<Ack>,
    next: &'a Receipt,
) -> impl Iterator<Item = (String, String)> + 'a {
    let staged = pending
        .filter(|ack| ack.revision == next.revision)
        .map(|ack| ack.staged)
        .unwrap_or_default();
    files.into_iter().filter(move |(p, _)| {
        old.get(p) != next.files.get(p)
            && staged.get(p).map(|s| &s.sha256) != next.files.get(p).map(|s| &s.sha256)
    })
}

fn batch_call(
    config: &CloudflareConfig,
    url: &str,
    batch: &Batch,
) -> Result<ParallelCall, HostError> {
    let body =
        serde_json::to_string(batch).map_err(|e| HostError::new("serialize", e.to_string()))?;
    let mut headers = auth_headers(config);
    headers.insert("content-type".to_owned(), "application/json".to_owned());
    let req = HttpRequest {
        method: "POST".to_owned(),
        url: url.to_owned(),
        headers,
        timeout_ms: Some(60_000),
        body: Some(body),
    };
    Ok(ParallelCall {
        service: services::HTTP.to_owned(),
        method: "request".to_owned(),
        input: encode(&req)?,
    })
}

fn verify_batch_response(
    url: &str,
    batch: &Batch,
    slot: Result<Value, String>,
) -> Result<(), HostError> {
    let value = slot.map_err(|msg| HostError::new("cloudflare_http", msg))?;
    let response: HttpResponse = serde_json::from_value(value)
        .map_err(|e| HostError::new("cloudflare_decode", e.to_string()))?;
    if !(200..300).contains(&response.status) {
        return Err(http_status_error(url, response.status, &response.body));
    }
    let ack: Ack = serde_json::from_str(&response.body)
        .map_err(|e| HostError::new("cloudflare_decode", e.to_string()))?;
    if ack != batch.ack() {
        return Err(failure("Invalid workspace batch acknowledgment"));
    }
    Ok(())
}

async fn upload_batches<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    url: &str,
    batches: &[Batch],
) -> Result<(), HostError> {
    for chunk in batches.chunks(BATCH_UPLOAD_CONCURRENCY) {
        if chunk.len() > 1 {
            let calls: Vec<ParallelCall> = chunk
                .iter()
                .map(|batch| batch_call(config, url, batch))
                .collect::<Result<_, _>>()?;
            if let Ok(results) = call_json::<_, _, Vec<Result<Value, String>>>(
                host,
                services::KERNEL_CONTROL,
                "call_parallel",
                &calls,
            )
            .await
                && results.len() == chunk.len()
            {
                for (batch, slot) in chunk.iter().zip(results) {
                    verify_batch_response(url, batch, slot)?;
                }
                continue;
            }
        }
        for batch in chunk {
            let ack: Ack = post_json(host, config, url, batch).await?;
            if ack != batch.ack() {
                return Err(failure("Invalid workspace batch acknowledgment"));
            }
        }
    }
    Ok(())
}

async fn publish<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    session: &str,
    batches: Vec<Batch>,
    commit: Commit,
) -> Result<(), HostError> {
    let key = key(config, session);
    let batch_url = worker_endpoint(config, session, "workspace/batch");
    upload_batches(host, config, &batch_url, &batches).await?;
    let url = worker_endpoint(config, session, "workspace/commit");
    let response: Value = post_json(host, config, &url, &commit).await?;
    let receipt: Receipt = serde_json::from_value(response["committed"].clone())
        .map_err(|e| failure(e.to_string()))?;
    if receipt != commit.manifest {
        return Err(HostError::new(
            "workspace_conflict",
            "Worker did not commit the requested workspace revision",
        ));
    }
    store::put(host, NAMESPACE, &key, &receipt).await
}

fn json_bytes(value: &impl serde::Serialize) -> Result<usize, HostError> {
    serde_json::to_vec(value)
        .map(|bytes| bytes.len())
        .map_err(|err| failure(err.to_string()))
}

fn validate_receipt(receipt: &Receipt, session: &str) -> Result<(), HostError> {
    if receipt.files.len() > MAX_TOTAL_FILES
        || json_bytes(receipt)? + session.len() + ROW_OVERHEAD > MAX_ROW_BYTES
    {
        return Err(failure("Workspace receipt exceeds storage limits"));
    }
    Ok(())
}

fn batches(
    files: impl Iterator<Item = (String, String)>,
    revision: &str,
) -> Result<Vec<Batch>, HostError> {
    let mut result = Vec::new();
    let mut batch = Files::new();
    let envelope = json_bytes(&Batch {
        revision: revision.to_owned(),
        files: Files::new(),
    })?;
    let mut bytes = envelope;
    for (path, content) in files {
        let entry = json_bytes(&(&path, &content))?;
        if !batch.is_empty() && (batch.len() >= BATCH_MAX_FILES || bytes + entry > BATCH_MAX_BYTES)
        {
            result.push(Batch {
                revision: revision.to_owned(),
                files: std::mem::take(&mut batch),
            });
            bytes = envelope;
        }
        bytes += entry;
        batch.insert(path, content);
    }
    if !batch.is_empty() {
        result.push(Batch {
            revision: revision.to_owned(),
            files: batch,
        });
    }
    Ok(result)
}

fn invalid_utf8(error: &HostError) -> bool {
    let text = error.message.to_ascii_lowercase();
    text.contains("did not contain valid utf-8") || text.contains("invalid utf-8")
}

fn uploadable_text(
    result: Result<String, HostError>,
    path: &str,
    session: &str,
) -> Result<Option<String>, HostError> {
    let text = match result {
        Err(err) if err.code == "file_too_large" || invalid_utf8(&err) => return Ok(None),
        other => other?,
    };
    if text.len() > MAX_SINGLE_FILE_BYTES
        || json_bytes(&(path, &text))? + session.len() + ROW_OVERHEAD > MAX_ROW_BYTES
    {
        return Ok(None);
    }
    Ok(Some(text))
}

struct Snapshot {
    files: Files,
    skipped: BTreeSet<String>,
    metadata: BTreeMap<String, Stamp>,
}

async fn snapshot<H: Host>(host: &H, root: &str, session: &str) -> Result<Snapshot, HostError> {
    let command = r#"if git rev-parse --is-inside-work-tree >/dev/null 2>&1; then
git ls-files -z --cached --others --exclude-standard && printf '\0' && git ls-files -z --deleted
else
find . -type d \( -name .git -o -name target -o -name node_modules -o -name build -o -name dist \) -prune -o -type f -print0 && printf '\0'
fi"#;
    let output = run_git_with_limit(host, root, command, Some(MAX_INVENTORY_BYTES)).await?;
    if !output.ends_with('\0') || output.contains('\u{fffd}') {
        return Err(failure("Incomplete workspace inventory"));
    }
    let mut names = output.split('\0');
    let paths = names
        .by_ref()
        .take_while(|p| !p.is_empty())
        .map(|p| p.strip_prefix("./").unwrap_or(p))
        .collect::<BTreeSet<_>>();
    let missing = names.collect::<BTreeSet<_>>();
    let (paths, skipped): (Vec<_>, Vec<_>) = paths
        .difference(&missing)
        .copied()
        .partition(|p| is_syncable_path(p));
    let mut skipped: BTreeSet<String> = skipped.into_iter().map(str::to_owned).collect();
    if paths.iter().any(|p| !valid_path(p)) {
        return Err(failure("Workspace inventory contains invalid paths"));
    }
    let mut files = Files::new();
    let mut metadata = BTreeMap::new();
    let mut bytes = 0;
    for chunk in paths.chunks(READ_CONCURRENCY) {
        let reads = chunk
            .iter()
            .map(|path| read_local_file(host, root, path))
            .collect();
        for (path, result) in chunk.iter().zip(join_all(reads).await) {
            let mode = result.as_ref().ok().and_then(|r| r.mode);
            let Some(text) = uploadable_text(result.map(|r| r.file.content), path, session)? else {
                skipped.insert((*path).to_owned());
                continue;
            };
            bytes += text.len();
            if files.len() >= MAX_TOTAL_FILES || bytes > MAX_TOTAL_BYTES {
                return Err(failure(format!("Workspace upload limit reached at {path}")));
            }
            metadata.insert((*path).to_owned(), Stamp::with_mode(&text, mode));
            files.insert((*path).to_owned(), text);
        }
    }
    Ok(Snapshot {
        files,
        skipped,
        metadata,
    })
}

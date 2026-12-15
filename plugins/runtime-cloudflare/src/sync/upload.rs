use super::hydration::collect_git_hydration;
use super::{
    CloudflareConfig, Host, HostError, NAMESPACE, active_project, get_json, is_syncable_path,
    join_all, post_json, read_local_file, run_git_with_limit, store, worker_endpoint,
};
use crate::api::{auth_headers, http_status_error};
use crate::host::{call_json, encode, join2};
use crate::workspace::{Ack, Batch, Commit, Files, Receipt, Stamp, stamps, valid_path};
use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::protocol::ParallelCall;
use nacho_contracts::services;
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

async fn head<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    session: &str,
) -> Result<(Option<Receipt>, Option<Ack>), HostError> {
    let url = worker_endpoint(config, session, "workspace/manifest");
    let head: Value = get_json(host, config, &url).await?;
    let remote: Option<Receipt> = serde_json::from_value(
        head.get("committed")
            .cloned()
            .ok_or_else(|| failure("Missing workspace receipt"))?,
    )
    .map_err(|e| failure(e.to_string()))?;
    let pending =
        serde_json::from_value(head["pending"].clone()).map_err(|e| failure(e.to_string()))?;
    Ok((remote, pending))
}

fn missing_local_workspace(error: &HostError) -> bool {
    let msg = error.message.to_ascii_lowercase();
    msg.contains("workspace directory not found")
        || msg.contains("no such file or directory")
        || msg.contains("cannot find the path specified")
}

pub(crate) async fn sync_project_workspace<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    session: &str,
) -> Result<(), HostError> {
    let Some(project) = active_project(host, session).await else {
        return Ok(());
    };
    let key = key(config, session);
    let local: Option<Receipt> = store::get(host, NAMESPACE, &key).await?;
    let (head_res, snap_res) = join2(
        head(host, config, session),
        snapshot(host, &project.root_path, session),
    )
    .await;
    let (files, skipped) = match snap_res {
        Ok(snap) => snap,
        Err(err) if missing_local_workspace(&err) => return Ok(()),
        Err(err) => return Err(err),
    };
    let (remote, pending) = head_res?;
    let metadata = snapshot_stamps(
        &files,
        skipped,
        remote.as_ref().filter(|r| r.project == project.id),
    );
    if let Some(current) = &remote
        && current.project == project.id
        && current.files == metadata
        && !current.revision.is_empty()
    {
        return store::put(host, NAMESPACE, &key, current).await;
    }
    if local != remote || local.as_ref().is_some_and(|r| r.project != project.id) {
        return Err(failure(
            "Workspace revision changed on another device. Reconcile changes before uploading.",
        ));
    }
    let old = local.unwrap_or_default();
    let deleted_files = verified_deletions(host, &project.root_path, &old, &metadata).await?;
    let manifest = Receipt {
        parent: old.revision,
        project: project.id.clone(),
        files: metadata,
        deleted_files,
        ..Receipt::default()
    };
    let mut commit = Commit {
        manifest,
        hydration: collect_git_hydration(host, &project).await,
    };
    commit.manifest.revision = commit
        .revision(session)
        .map_err(|e| failure(e.to_string()))?;
    validate_receipt(&commit.manifest, session)?;
    let changed = missing(files, &old.files, pending, &commit.manifest);
    let batches = batches(changed, &commit.manifest.revision)?;
    publish(host, config, session, batches, commit).await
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
    files: &Files,
    skipped: BTreeSet<String>,
    remote: Option<&Receipt>,
) -> BTreeMap<String, Stamp> {
    let mut metadata = stamps(files);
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
    files
        .into_iter()
        .filter(move |(p, _)| old.get(p) != next.files.get(p) && staged.get(p) != next.files.get(p))
}

fn batch_call(config: &CloudflareConfig, url: &str, batch: &Batch) -> Result<ParallelCall, HostError> {
    let body = serde_json::to_string(batch).map_err(|e| HostError::new("serialize", e.to_string()))?;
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

fn verify_batch_response(url: &str, batch: &Batch, slot: Result<Value, String>) -> Result<(), HostError> {
    let value = slot.map_err(|msg| HostError::new("cloudflare_http", msg))?;
    let response: HttpResponse =
        serde_json::from_value(value).map_err(|e| HostError::new("cloudflare_decode", e.to_string()))?;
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
        return Err(failure(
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

async fn snapshot<H: Host>(
    host: &H,
    root: &str,
    session: &str,
) -> Result<(Files, BTreeSet<String>), HostError> {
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
    let mut bytes = 0;
    for chunk in paths.chunks(READ_CONCURRENCY) {
        let reads = chunk
            .iter()
            .map(|path| read_local_file(host, root, path))
            .collect();
        for (path, result) in chunk.iter().zip(join_all(reads).await) {
            let Some(text) = uploadable_text(result, path, session)? else {
                skipped.insert((*path).to_owned());
                continue;
            };
            bytes += text.len();
            if files.len() >= MAX_TOTAL_FILES || bytes > MAX_TOTAL_BYTES {
                return Err(failure(format!("Workspace upload limit reached at {path}")));
            }
            files.insert((*path).to_owned(), text);
        }
    }
    Ok((files, skipped))
}

#[cfg(test)]
mod tests;

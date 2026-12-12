use super::hydration::collect_git_hydration;
use super::{
    CloudflareConfig, Host, HostError, NAMESPACE, active_project, get_json, is_syncable_path,
    join_all, post_json, read_local_file, run_git, store, worker_endpoint,
};
use crate::workspace::{Ack, Batch, Commit, Files, Receipt, stamps, valid_path};
use serde_json::Value;

const MAX_TOTAL_FILES: usize = 1_500;
const MAX_TOTAL_BYTES: usize = 16 * 1024 * 1024;
const MAX_SINGLE_FILE_BYTES: usize = 256 * 1024;
const BATCH_MAX_FILES: usize = 300;
const BATCH_MAX_BYTES: usize = 2 * 1024 * 1024;
const READ_CONCURRENCY: usize = 64;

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
    let (remote, pending) = head(host, config, session).await?;
    let files = snapshot(host, &project.root_path).await?;
    let metadata = stamps(&files);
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
    let deleted_files: std::collections::BTreeSet<String> = old
        .files
        .keys()
        .filter(|p| !files.contains_key(*p))
        .cloned()
        .collect();
    for path in &deleted_files {
        if super::pull::current(host, &project.root_path, path)
            .await?
            .is_some()
        {
            return Err(failure(format!(
                "Refusing to delete a file omitted from inventory: {path}"
            )));
        }
    }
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
    let changed = missing(files, &old.files, pending, &commit.manifest);
    let batches = batches(changed, &commit.manifest.revision);
    publish(host, config, session, batches, commit).await
}

fn missing<'a>(
    files: Files,
    old: &'a std::collections::BTreeMap<String, crate::workspace::Stamp>,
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

async fn publish<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    session: &str,
    batches: Vec<Batch>,
    commit: Commit,
) -> Result<(), HostError> {
    let key = key(config, session);
    for batch in batches {
        let url = worker_endpoint(config, session, "workspace/batch");
        let ack: Ack = post_json(host, config, &url, &batch).await?;
        if ack != batch.ack() {
            return Err(failure("Invalid workspace batch acknowledgment"));
        }
    }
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

fn batches(files: impl Iterator<Item = (String, String)>, revision: &str) -> Vec<Batch> {
    let mut result = Vec::new();
    let mut batch = Files::new();
    let mut bytes = 0;
    for (path, content) in files {
        if batch.len() >= BATCH_MAX_FILES || bytes + content.len() > BATCH_MAX_BYTES {
            result.push(Batch {
                revision: revision.to_owned(),
                files: std::mem::take(&mut batch),
            });
            bytes = 0;
        }
        bytes += content.len();
        batch.insert(path, content);
    }
    if !batch.is_empty() {
        result.push(Batch {
            revision: revision.to_owned(),
            files: batch,
        });
    }
    result
}

async fn snapshot<H: Host>(host: &H, root: &str) -> Result<Files, HostError> {
    let command = r#"if git rev-parse --is-inside-work-tree >/dev/null 2>&1; then
git ls-files -z --cached --others --exclude-standard && printf '\0' && git ls-files -z --deleted
else
find . -type d \( -name .git -o -name target -o -name node_modules -o -name build -o -name dist \) -prune -o -type f -print0 && printf '\0'
fi"#;
    let output = run_git(host, root, command).await?;
    if !output.ends_with('\0') || output.contains('\u{fffd}') {
        return Err(failure("Incomplete workspace inventory"));
    }
    let mut names = output.split('\0');
    let paths = names
        .by_ref()
        .take_while(|p| !p.is_empty())
        .map(|p| p.strip_prefix("./").unwrap_or(p))
        .filter(|p| is_syncable_path(p))
        .collect::<std::collections::BTreeSet<_>>();
    let missing = names.collect::<std::collections::BTreeSet<_>>();
    let paths = paths.difference(&missing).copied().collect::<Vec<_>>();
    if paths.len() > MAX_TOTAL_FILES || paths.iter().any(|p| !valid_path(p)) {
        return Err(failure(
            "Workspace inventory exceeds file limit or contains invalid paths",
        ));
    }
    let mut files = Files::new();
    let mut bytes = 0;
    for chunk in paths.chunks(READ_CONCURRENCY) {
        let reads = chunk
            .iter()
            .map(|path| read_local_file(host, root, path))
            .collect();
        for (path, result) in chunk.iter().zip(join_all(reads).await) {
            let text = result?;
            bytes += text.len();
            if text.len() > MAX_SINGLE_FILE_BYTES || bytes > MAX_TOTAL_BYTES {
                return Err(failure(format!("Workspace upload limit reached at {path}")));
            }
            files.insert((*path).to_owned(), text);
        }
    }
    Ok(files)
}

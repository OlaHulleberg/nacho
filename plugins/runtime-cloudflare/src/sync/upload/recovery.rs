use std::collections::BTreeSet;

use nacho_contracts::projects::{LocalFsWriteReq, ProjectInfo};
use nacho_contracts::services;
use serde_json::json;

use crate::api::{post_json, worker_endpoint};
use crate::host::call_void;
use crate::store;
use crate::workspace::Files;

use super::super::{fetch_remote_changes, RemoteChangesPayload};
use super::{
    CloudflareConfig, Commit, Host, HostError, NAMESPACE, Receipt, RemoteHead, Stamp, batches,
    failure, head, key, upload_batches, validate_receipt, valid_path,
};

pub(super) fn is_concurrent_conflict(error: &HostError) -> bool {
    error.code == "workspace_conflict" && error.message.contains("Concurrent workspace edit:")
}

pub(super) async fn commit_remote_changes<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    session: &str,
    project: &ProjectInfo,
    local: Option<&Receipt>,
) -> Result<Option<Receipt>, HostError> {
    let Some(old) = local.filter(|receipt| !receipt.revision.is_empty()) else {
        return Ok(None);
    };
    let current = head(host, config, session).await?;
    if current.receipt.as_ref() != Some(old) {
        return Ok(None);
    }
    let changes = fetch_remote_changes(host, config, session).await?;
    if !changes.conflicts.is_empty()
        || (changes.files.is_empty() && changes.deleted_files.is_empty())
        || changes
            .files
            .keys()
            .chain(&changes.deleted_files)
            .any(|path| !valid_path(path))
        || project.root_path.trim().is_empty()
    {
        return Ok(None);
    }
    backup_remote_changes(host, &project.root_path, session, &changes).await?;
    let commit = build_remote_commit(session, old, &current, &changes)?;
    let stage = RemoteStage {
        old,
        files: &changes.files,
        commit: &commit,
    };
    stage_and_commit(host, config, session, &stage).await?;
    let receipt = commit.manifest;
    let store_key = key(config, session);
    store::put(host, NAMESPACE, &store_key, &receipt).await?;
    Ok(Some(receipt))
}

fn build_remote_commit(
    session: &str,
    old: &Receipt,
    current: &RemoteHead,
    changes: &RemoteChangesPayload,
) -> Result<Commit, HostError> {
    let mut files = old.files.clone();
    for (path, content) in &changes.files {
        files.insert(path.clone(), Stamp::new(content));
    }
    for path in &changes.deleted_files {
        files.remove(path);
    }
    let deleted_files: BTreeSet<String> = old
        .files
        .keys()
        .filter(|path| !files.contains_key(*path))
        .cloned()
        .collect();
    let manifest = Receipt {
        parent: old.revision.clone(),
        project: old.project.clone(),
        files,
        deleted_files,
        ..Receipt::default()
    };
    let mut commit = Commit {
        manifest,
        hydration: current.hydration.clone(),
        origin: current.origin.clone(),
    };
    commit.manifest.revision = commit
        .revision(session)
        .map_err(|err| failure(err.to_string()))?;
    validate_receipt(&commit.manifest, session)?;
    Ok(commit)
}

struct RemoteStage<'a> {
    old: &'a Receipt,
    files: &'a Files,
    commit: &'a Commit,
}

async fn stage_and_commit<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    session: &str,
    stage: &RemoteStage<'_>,
) -> Result<(), HostError> {
    let changed: Vec<(String, String)> = stage
        .files
        .iter()
        .filter(|(path, content)| stage.old.files.get(*path) != Some(&Stamp::new(content)))
        .map(|(path, content)| (path.clone(), content.clone()))
        .collect();
    let remote_batches = batches(changed.into_iter(), &stage.commit.manifest.revision)?;
    let batch_url = worker_endpoint(config, session, "workspace/batch");
    upload_batches(host, config, &batch_url, &remote_batches).await?;
    let url = worker_endpoint(config, session, "workspace/commit");
    let response: serde_json::Value = post_json(host, config, &url, stage.commit).await?;
    let committed: Receipt = serde_json::from_value(response["committed"].clone())
        .map_err(|err| failure(err.to_string()))?;
    if committed != stage.commit.manifest {
        return Err(failure(
            "Worker did not commit the remote workspace changes",
        ));
    }
    Ok(())
}

async fn backup_remote_changes<H: Host>(
    host: &H,
    root: &str,
    session: &str,
    changes: &RemoteChangesPayload,
) -> Result<(), HostError> {
    let dir = format!(
        ".git/nacho-conflicts/{}/{}",
        safe_segment(session),
        crate::release::now_ms()
    );
    let metadata = json!({
        "session_id": session,
        "files": changes.files.keys().collect::<Vec<_>>(),
        "deleted_files": changes.deleted_files,
    });
    write_backup(host, root, &format!("{dir}/conflict.json"), metadata.to_string()).await?;
    for (path, content) in &changes.files {
        write_backup(host, root, &format!("{dir}/{path}"), content.clone()).await?;
    }
    Ok(())
}

async fn write_backup<H: Host>(
    host: &H,
    root: &str,
    path: &str,
    content: String,
) -> Result<(), HostError> {
    let req = LocalFsWriteReq {
        root: root.to_owned(),
        path: path.to_owned(),
        content,
    };
    call_void(host, services::FS_LOCAL, "write", &req).await
}

fn safe_segment(raw: &str) -> String {
    raw.chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
                ch
            } else {
                '_'
            }
        })
        .collect()
}

use std::collections::{BTreeMap, BTreeSet};

use nacho_boat_client::ownership::digest;
use nacho_contracts::exec::{ExecWorkspaceReq, ExecWorkspaceRes};
use nacho_contracts::sandbox::SandboxExecReq;
use nacho_contracts::services;
use serde_json::json;

use crate::client::{self, BoatConfig};
use crate::host::{Host, HostError, call_json};
use crate::hydrate::{BoatSessionState, SyncChanges, collect_sync_changes};
use crate::sync;

#[derive(Default)]
pub(super) struct PostExecDelta {
    pub file_changes: BTreeMap<String, String>,
    pub deleted_files: Vec<String>,
    pub workspace_committed: bool,
}

pub(super) async fn post_exec_sync(
    host: &impl Host,
    cfg: &BoatConfig,
    session: &mut BoatSessionState,
    req: &SandboxExecReq,
) -> Result<Option<PostExecDelta>, HostError> {
    if !req.exec.workspace_deferred
        || !session.hydrated
        || session.revision.is_none()
        || session.diverged_baseline.is_some()
        || session.sync.is_some()
    {
        return Ok(None);
    }
    let delta = collect_sync_changes(host, cfg, &session.sandbox_id).await?;
    if delta.revision == session.revision
        && delta.files.is_empty()
        && delta.deleted_files.is_empty()
    {
        return Ok(None);
    }
    let id = &req.exec.session_id;
    let mut state = sync::acquire(host, cfg, id, session).await?;
    let applied = match commit_current(host, cfg, id, &mut state, delta).await {
        Ok(Some(applied)) => applied,
        result => {
            sync::release_preparing(host, id, &state).await;
            return result;
        }
    };
    if let Err(error) = advance_baseline(host, cfg, id, &mut state, &applied).await {
        sync::release_preparing(host, id, &state).await;
        warn(host, id, "advance_baseline", &error).await;
    } else {
        state.verified_at_ms = session.verified_at_ms;
        state.archive_after_ms = session.archive_after_ms;
        *session = state;
    }
    Ok(Some(applied))
}

pub(super) async fn warn(host: &impl Host, id: &str, phase: &str, error: &HostError) {
    let _ = host
        .emit(
            "workspace.sync",
            json!({
                "session_id": id, "phase": phase, "level": "warning", "code": error.code
            }),
        )
        .await;
}

async fn commit_current(
    host: &impl Host,
    cfg: &BoatConfig,
    id: &str,
    state: &mut BoatSessionState,
    mut delta: SyncChanges,
) -> Result<Option<PostExecDelta>, HostError> {
    if state.revision != delta.revision {
        delta = collect_sync_changes(host, cfg, &state.sandbox_id).await?;
        if state.revision != delta.revision {
            sync::refresh_head(host, id, state, delta.revision.clone()).await?;
        }
    }
    if delta.files.is_empty() && delta.deleted_files.is_empty() {
        return Ok(None);
    }
    commit_delta(host, id, state, delta).await
}

async fn commit_delta(
    host: &impl Host,
    id: &str,
    state: &BoatSessionState,
    delta: SyncChanges,
) -> Result<Option<PostExecDelta>, HostError> {
    if !state.hydrated || state.revision != delta.revision || state.diverged_baseline.is_some() {
        return Err(HostError::new(
            "boat_busy",
            "Workspace revision changed during commit",
        ));
    }
    let expected_hashes = delta
        .files
        .keys()
        .chain(&delta.deleted_files)
        .map(|path| (path.clone(), state.inputs.get(path).cloned()))
        .collect();
    let mut request = ExecWorkspaceReq {
        session_id: id.into(),
        op: "commit".into(),
        files: delta.files,
        deleted_files: delta.deleted_files,
        expected_hashes,
        ..ExecWorkspaceReq::default()
    };
    let res: ExecWorkspaceRes = call_json(host, services::WORKSPACE, "commit", &request).await?;
    let modified: BTreeSet<_> = res.modified.into_iter().collect();
    let deleted: BTreeSet<_> = res.deleted.into_iter().collect();
    request.files.retain(|path, _| modified.contains(path));
    request.deleted_files.retain(|path| deleted.contains(path));
    if request.files.is_empty() && request.deleted_files.is_empty() {
        return Ok(None);
    }
    Ok(Some(PostExecDelta {
        file_changes: request.files,
        deleted_files: request.deleted_files,
        workspace_committed: true,
    }))
}

async fn advance_baseline(
    host: &impl Host,
    cfg: &BoatConfig,
    id: &str,
    state: &mut BoatSessionState,
    applied: &PostExecDelta,
) -> Result<(), HostError> {
    let hashes: BTreeMap<_, _> = applied
        .file_changes
        .iter()
        .map(|(path, text)| (path.clone(), digest(text)))
        .collect();
    let manifest = json!({
        "initial": false,
        "previous": state.revision,
        "hydration": null,
        "rehydrate": false,
        "baseline_only": true,
        "baseline_hashes": hashes,
        "deleted": applied.deleted_files,
    })
    .to_string();
    let revision = digest(&manifest);
    let staged = format!("/tmp/nacho-{}.json", state.staging_key(&revision));
    client::write_file(host, cfg, &state.sandbox_id, &staged, &manifest).await?;
    state.inputs.extend(hashes);
    for path in &applied.deleted_files {
        state.inputs.remove(path);
    }
    sync::commit_phase(host, id, state, Some(&revision)).await?;
    sync::apply(host, cfg, state, (id, &revision), &BTreeMap::new()).await?;
    state.revision = Some(revision);
    state.sync = None;
    Ok(())
}

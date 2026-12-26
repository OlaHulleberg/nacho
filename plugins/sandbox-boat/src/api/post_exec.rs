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
) -> Option<PostExecDelta> {
    if !req.exec.workspace_deferred
        || !session.hydrated
        || session.revision.is_none()
        || session.diverged_baseline.is_some()
        || session.sync.is_some()
    {
        return None;
    }
    let delta = collect_sync_changes(host, cfg, &session.sandbox_id)
        .await
        .ok()?;
    if delta.revision.is_none() || (delta.files.is_empty() && delta.deleted_files.is_empty()) {
        return None;
    }
    let id = &req.exec.session_id;
    let mut state = sync::acquire(host, cfg, id, session).await.ok()?;
    let Some(applied) = commit_delta(host, id, &state, delta).await else {
        sync::release_preparing(host, id, &state).await;
        return None;
    };
    if advance_baseline(host, cfg, id, &mut state, &applied)
        .await
        .is_ok()
    {
        state.verified_at_ms = session.verified_at_ms;
        state.archive_after_ms = session.archive_after_ms;
        *session = state;
    } else {
        sync::release_preparing(host, id, &state).await;
    }
    Some(applied)
}

async fn commit_delta(
    host: &impl Host,
    id: &str,
    state: &BoatSessionState,
    delta: SyncChanges,
) -> Option<PostExecDelta> {
    if !state.hydrated || state.revision != delta.revision || state.diverged_baseline.is_some() {
        return None;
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
    let res: ExecWorkspaceRes = call_json(host, services::WORKSPACE, "commit", &request)
        .await
        .ok()?;
    let modified: BTreeSet<_> = res.modified.into_iter().collect();
    let deleted: BTreeSet<_> = res.deleted.into_iter().collect();
    request.files.retain(|path, _| modified.contains(path));
    request.deleted_files.retain(|path| deleted.contains(path));
    if request.files.is_empty() && request.deleted_files.is_empty() {
        return None;
    }
    Some(PostExecDelta {
        file_changes: request.files,
        deleted_files: request.deleted_files,
        workspace_committed: true,
    })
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

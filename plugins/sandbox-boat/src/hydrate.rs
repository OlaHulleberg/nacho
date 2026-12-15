use std::collections::{BTreeMap, BTreeSet};

use nacho_boat_client::ownership::digest;
use nacho_contracts::exec::ExecRequest;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::client::{self, BoatCommandRes, BoatConfig};
use crate::host::{Host, HostError};
use crate::manifest::WORKSPACE_ROOT;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct BoatSessionState {
    pub sandbox_id: String,
    #[serde(default)]
    pub generation: u64,
    #[serde(default)]
    pub machine_type: String,
    #[serde(default)]
    pub hydrated: bool,
    #[serde(default)]
    pub inputs: BTreeMap<String, String>,
    #[serde(default)]
    pub revision: Option<String>,
}

pub(crate) async fn ensure_workspace_synced<H: Host>(
    host: &H,
    cfg: &BoatConfig,
    session: &mut BoatSessionState,
    req: &ExecRequest,
    pending_deletes: &[String],
) -> Result<(), HostError> {
    let mut deleted: BTreeSet<_> = pending_deletes.iter().collect();
    deleted.extend(
        session
            .inputs
            .keys()
            .filter(|p| !req.workspace_files.contains_key(*p)),
    );
    let mut inputs = BTreeMap::new();
    let mut files = BTreeMap::new();
    for (path, content) in &req.workspace_files {
        if deleted.contains(path) {
            continue;
        }
        let hash = digest(content.as_bytes());
        if session.inputs.get(path) != Some(&hash) {
            files.insert(path, content);
        }
        inputs.insert(path.clone(), hash);
    }
    if session.hydrated && files.is_empty() && deleted.is_empty() {
        return Ok(());
    }
    let update = json!({
        "initial": !session.hydrated,
        "previous": session.revision,
        "hydration": req.hydration.as_ref().filter(|_| !session.hydrated),
        "files": files,
        "deleted": deleted,
    })
    .to_string();
    let revision = digest(update.as_bytes());
    let staged = format!("/tmp/nacho-{revision}.json");
    client::write_file(host, cfg, &session.sandbox_id, &staged, &update).await?;
    workspace_command(host, cfg, &session.sandbox_id, &revision).await?;
    session.hydrated = true;
    session.revision = Some(revision);
    session.inputs = inputs;
    Ok(())
}

async fn workspace_command<H: Host>(
    host: &H,
    cfg: &BoatConfig,
    sandbox_id: &str,
    operation: &str,
) -> Result<String, HostError> {
    let script = include_str!("workspace.py");
    let command =
        format!("python3 - {WORKSPACE_ROOT} {operation} <<'NACHO_PY'\n{script}\nNACHO_PY");
    let output = client::run_command(
        host,
        cfg,
        sandbox_id,
        json!({ "command": command, "timeoutSeconds": 180 }),
    )
    .await?;
    checked_output(output)
}

fn checked_output(output: BoatCommandRes) -> Result<String, HostError> {
    if output.ok == Some(false) || output.timed_out || output.exit_code != Some(0) {
        return Err(HostError::new(
            "boat_workspace",
            format!(
                "Workspace command failed (exit {:?}, timed out {}): {}",
                output.exit_code, output.timed_out, output.stderr
            ),
        ));
    }
    Ok(output.stdout)
}

pub(crate) async fn collect_changes<H: Host>(
    host: &H,
    cfg: &BoatConfig,
    sandbox_id: &str,
) -> Result<Value, HostError> {
    let raw = workspace_command(host, cfg, sandbox_id, "changes").await?;
    let changes: Value = serde_json::from_str(&raw)
        .map_err(|err| HostError::new("boat_changes", err.to_string()))?;
    if changes["source"] != "boat_vm"
        || !changes["files"].is_object()
        || !changes["deleted_files"].is_array()
        || !changes["diffs"].is_object()
        || !changes["status"].is_object()
    {
        return Err(HostError::new(
            "boat_changes",
            "Incomplete workspace changes",
        ));
    }
    Ok(changes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requires_explicit_success() {
        for (exit_code, timed_out) in [(None, false), (Some(1), false), (Some(0), true)] {
            assert!(
                checked_output(BoatCommandRes {
                    exit_code,
                    timed_out,
                    ..Default::default()
                })
                .is_err()
            );
        }
    }
}

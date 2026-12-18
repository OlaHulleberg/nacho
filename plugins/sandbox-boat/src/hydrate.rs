use std::collections::{BTreeMap, BTreeSet};

use nacho_boat_client::ownership::digest;
use nacho_contracts::exec::ExecRequest;
use nacho_contracts::workspace_git::WorkspaceGitAccessRes;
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
    #[serde(default)]
    pub helper_version: String,
    #[serde(default)]
    pub hydration_signature: Option<String>,
}

pub(crate) struct WorkspaceSync<'a> {
    pub pending_deletes: &'a [String],
    pub env: &'a BTreeMap<String, String>,
}

fn hydration_digest(hydration: &nacho_contracts::exec::RepoHydration) -> String {
    let metadata = json!({
        "remote_url": hydration.remote_url,
        "branch": hydration.branch,
        "commit": hydration.commit,
        "bundle": hydration.bundle_base64,
        "patch": hydration.patch,
    });
    digest(metadata.to_string().as_bytes())
}

pub(crate) async fn ensure_workspace_synced<H: Host>(
    host: &H,
    cfg: &BoatConfig,
    session: &mut BoatSessionState,
    req: &ExecRequest,
    sync: &WorkspaceSync<'_>,
) -> Result<(), HostError> {
    let mut deleted: BTreeSet<_> = sync.pending_deletes.iter().collect();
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
    let hydration_signature = req.hydration.as_ref().map(hydration_digest);
    let rehydrate = session.hydrated
        && req.hydration.is_some()
        && session.hydration_signature != hydration_signature;
    if session.hydrated && files.is_empty() && deleted.is_empty() && !rehydrate {
        return Ok(());
    }
    let update = json!({
        "initial": !session.hydrated,
        "previous": session.revision,
        "hydration": req.hydration.as_ref().filter(|_| !session.hydrated || rehydrate),
        "rehydrate": rehydrate,
        "files": files,
        "deleted": deleted,
    })
    .to_string();
    let revision = digest(update.as_bytes());
    let staged = format!("/tmp/nacho-{revision}.json");
    client::write_file(host, cfg, &session.sandbox_id, &staged, &update).await?;
    workspace_command(host, cfg, &session.sandbox_id, &revision, sync.env).await?;
    session.hydrated = true;
    session.revision = Some(revision);
    session.inputs = inputs;
    session.hydration_signature = hydration_signature;
    Ok(())
}

async fn workspace_command<H: Host>(
    host: &H,
    cfg: &BoatConfig,
    sandbox_id: &str,
    operation: &str,
    env: &BTreeMap<String, String>,
) -> Result<String, HostError> {
    let script = include_str!("workspace.py");
    let command =
        format!("python3 - {WORKSPACE_ROOT} {operation} <<'NACHO_PY'\n{script}\nNACHO_PY");
    let output = client::run_command(
        host,
        cfg,
        sandbox_id,
        json!({ "command": command, "timeoutSeconds": 180, "env": env }),
    )
    .await?;
    checked_output(output)
}

fn conflicting_git_var(key: &str) -> bool {
    matches!(
        key,
        "GIT_CONFIG"
            | "GIT_CONFIG_COUNT"
            | "GIT_CONFIG_PARAMETERS"
            | "GIT_CONFIG_GLOBAL"
            | "GIT_CONFIG_SYSTEM"
            | "GIT_CONFIG_NOSYSTEM"
            | "GIT_ASKPASS"
            | "SSH_ASKPASS"
            | "GIT_SSH"
            | "GIT_SSH_COMMAND"
            | "GIT_TERMINAL_PROMPT"
            | "GIT_CREDENTIAL_HELPER"
    ) || key.starts_with("GIT_CONFIG_KEY_")
        || key.starts_with("GIT_CONFIG_VALUE_")
}

pub(crate) fn merged_env(
    base: &BTreeMap<String, String>,
    access: Option<&WorkspaceGitAccessRes>,
) -> BTreeMap<String, String> {
    let Some(access) = access else {
        return base.clone();
    };
    if access.env.is_empty() {
        return base.clone();
    }
    let mediated = access.env.contains_key("NACHO_GIT_CAPABILITY");
    let mut env: BTreeMap<String, String> = base
        .iter()
        .filter(|(key, _)| !mediated || !conflicting_git_var(key))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    env.extend(access.env.clone());
    env
}

pub(crate) async fn install_helper<H: Host>(
    host: &H,
    cfg: &BoatConfig,
    sandbox_id: &str,
    access: &WorkspaceGitAccessRes,
    session: &mut BoatSessionState,
) -> Result<(), HostError> {
    let version = access.helper_version.trim();
    if version.is_empty() || access.helper_source.is_empty() || session.helper_version == version {
        return Ok(());
    }
    if !version
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        return Err(HostError::new("boat_workspace", "Invalid Git helper version"));
    }
    let base = format!("/tmp/nacho-git/{version}");
    let helper = format!("{base}/git_access.py");
    let hook = format!("{base}/hooks/pre-push");
    client::write_file(host, cfg, sandbox_id, &helper, &access.helper_source).await?;
    let hook_body = "#!/bin/sh\nexec python3 \"$NACHO_GIT_HELPER_PATH\" pre-push \"$@\"\n";
    client::write_file(host, cfg, sandbox_id, &hook, hook_body).await?;
    let command = format!("chmod 700 '{helper}' '{hook}'");
    let output = client::run_command(
        host,
        cfg,
        sandbox_id,
        json!({ "command": command, "timeoutSeconds": 30 }),
    )
    .await?;
    checked_output(output)?;
    session.helper_version = version.to_owned();
    Ok(())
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
    let env = BTreeMap::new();
    let raw = workspace_command(host, cfg, sandbox_id, "changes", &env).await?;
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

use std::collections::{BTreeMap, BTreeSet};

use nacho_boat_client::ownership::digest;
use nacho_contracts::exec::ExecRequest;
use nacho_contracts::services;
use nacho_contracts::workspace::{FileFingerprint, FileFingerprintsRes, ReadFilesReq, ReadFilesRes, SnapshotReq};
use nacho_contracts::workspace_git::WorkspaceGitAccessRes;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::client::{self, BoatCommandRes, BoatConfig};
use crate::host::{Host, HostError, call_json};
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

const SYNC_CHUNK_BYTES: usize = 256 * 1024;
const SYNC_CHUNK_FILES: usize = 32;

const GIT_WRAPPER: &str = r#"#!/bin/sh
if [ -n "${NACHO_GIT_HELPER_PATH:-}" ] && [ "${NACHO_GIT_SKIP_INTENT:-}" != "1" ] && [ -n "${NACHO_GIT_COAUTHOR_TRAILER:-}" ]; then
  is_commit=0
  skip=0
  for arg in "$@"; do
    if [ "$skip" = "1" ]; then
      skip=0
      continue
    fi
    case "$arg" in
      -C|-c|--git-dir|--work-tree|--namespace|--super-prefix|--config-env)
        skip=1
        ;;
      commit)
        is_commit=1
        break
        ;;
      -*)
        ;;
      *)
        break
        ;;
    esac
  done
  if [ "$is_commit" = "1" ]; then
    exec python3 "$NACHO_GIT_HELPER_PATH" commit "$@"
  fi
fi
exec /usr/bin/git "$@"
"#;

struct DeferredPlan {
    current: BTreeMap<String, FileFingerprint>,
    changed: Vec<String>,
    deleted: Vec<String>,
    hydration_signature: Option<String>,
    rehydrate: bool,
}

struct DeferredSyncIo<'a, H: Host> {
    host: &'a H,
    cfg: &'a BoatConfig,
    session_id: &'a str,
    sandbox_id: &'a str,
    prefix: &'a str,
}

pub(crate) async fn ensure_workspace_synced<H: Host>(
    host: &H,
    cfg: &BoatConfig,
    session: &mut BoatSessionState,
    req: &ExecRequest,
    sync: &WorkspaceSync<'_>,
) -> Result<(), HostError> {
    if req.workspace_deferred {
        return ensure_deferred_synced(host, cfg, session, req, sync).await;
    }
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

async fn deferred_plan<H: Host>(
    host: &H,
    req: &ExecRequest,
    session: &BoatSessionState,
    pending_deletes: &[String],
) -> Result<Option<DeferredPlan>, HostError> {
    let request = SnapshotReq {
        session_id: req.session_id.clone(),
    };
    let fingerprints: FileFingerprintsRes =
        call_json(host, services::WORKSPACE, "fingerprints", &request).await?;
    let current = fingerprints.files;
    let mut deleted: BTreeSet<String> = pending_deletes
        .iter()
        .filter(|path| !current.contains_key(*path))
        .cloned()
        .collect();
    for path in session.inputs.keys() {
        if !current.contains_key(path) {
            deleted.insert(path.clone());
        }
    }
    let hydration_signature = req.hydration.as_ref().map(hydration_digest);
    let rehydrate = session.hydrated
        && req.hydration.is_some()
        && session.hydration_signature != hydration_signature;
    let changed: Vec<String> = current
        .iter()
        .filter(|(path, fingerprint)| {
            session.inputs.get(*path) != Some(&fingerprint.sha256)
        })
        .map(|(path, _)| path.clone())
        .collect();
    if session.hydrated && changed.is_empty() && deleted.is_empty() && !rehydrate {
        return Ok(None);
    }
    Ok(Some(DeferredPlan {
        current,
        changed,
        deleted: deleted.into_iter().collect(),
        hydration_signature,
        rehydrate,
    }))
}

fn deferred_sync_prefix(session_id: &str, session: &BoatSessionState, plan: &DeferredPlan) -> String {
    let files: BTreeMap<&str, (&str, usize)> = plan
        .current
        .iter()
        .map(|(path, fingerprint)| {
            (
                path.as_str(),
                (fingerprint.sha256.as_str(), fingerprint.size),
            )
        })
        .collect();
    digest(
        json!({
            "session": session_id,
            "previous": session.revision,
            "hydrated": session.hydrated,
            "hydration": &plan.hydration_signature,
            "rehydrate": plan.rehydrate,
            "files": files,
            "deleted": &plan.deleted,
        })
        .to_string(),
    )
}

fn next_chunk_batch(
    changed: &[String],
    fingerprints: &BTreeMap<String, FileFingerprint>,
    start: usize,
) -> (Vec<String>, usize) {
    let mut paths = Vec::new();
    let mut bytes = 0usize;
    let mut index = start;
    while index < changed.len() {
        let path = &changed[index];
        let size = fingerprints.get(path).map_or(0, |item| item.size);
        if !paths.is_empty()
            && (paths.len() >= SYNC_CHUNK_FILES
                || bytes.saturating_add(size) > SYNC_CHUNK_BYTES)
        {
            break;
        }
        paths.push(path.clone());
        bytes = bytes.saturating_add(size);
        index += 1;
    }
    (paths, index)
}

async fn upload_deferred_chunks<H: Host>(
    io: &DeferredSyncIo<'_, H>,
    plan: &DeferredPlan,
) -> Result<Vec<String>, HostError> {
    let mut chunks = Vec::new();
    let mut cursor = 0usize;
    while cursor < plan.changed.len() {
        let (batch, next) = next_chunk_batch(&plan.changed, &plan.current, cursor);
        cursor = next;
        let request = ReadFilesReq {
            session_id: io.session_id.to_owned(),
            paths: batch,
        };
        let response: ReadFilesRes =
            call_json(io.host, services::WORKSPACE, "read_files", &request).await?;
        let text = serde_json::to_string(&response.files)
            .map_err(|error| HostError::new("serialize", error.to_string()))?;
        let path = format!("/tmp/nacho-{}-{}.json", io.prefix, chunks.len());
        client::write_file(io.host, io.cfg, io.sandbox_id, &path, &text).await?;
        chunks.push(path);
    }
    Ok(chunks)
}

async fn ensure_deferred_synced<H: Host>(
    host: &H,
    cfg: &BoatConfig,
    session: &mut BoatSessionState,
    req: &ExecRequest,
    sync: &WorkspaceSync<'_>,
) -> Result<(), HostError> {
    let Some(plan) = deferred_plan(host, req, session, sync.pending_deletes).await? else {
        return Ok(());
    };
    let sandbox_id = session.sandbox_id.clone();
    let prefix = deferred_sync_prefix(&req.session_id, session, &plan);
    let io = DeferredSyncIo {
        host,
        cfg,
        session_id: &req.session_id,
        sandbox_id: &sandbox_id,
        prefix: &prefix,
    };
    let chunks = upload_deferred_chunks(&io, &plan).await?;
    let request = json!({
        "initial": !session.hydrated,
        "previous": &session.revision,
        "hydration": &req.hydration,
        "rehydrate": plan.rehydrate,
        "files": {},
        "chunks": chunks,
        "deleted": &plan.deleted,
    });
    let text = serde_json::to_string(&request)
        .map_err(|error| HostError::new("serialize", error.to_string()))?;
    let operation = digest(text.as_bytes());
    let staged = format!("/tmp/nacho-{operation}.json");
    client::write_file(host, cfg, &sandbox_id, &staged, &text).await?;
    workspace_command(host, cfg, &sandbox_id, &operation, sync.env).await?;
    session.hydrated = true;
    session.revision = Some(operation);
    session.inputs = plan
        .current
        .into_iter()
        .map(|(path, fingerprint)| (path, fingerprint.sha256))
        .collect();
    session.hydration_signature = plan.hydration_signature;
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

fn config_value(env: &BTreeMap<String, String>, name: &str, fallback: &str) -> String {
    for (key, value) in env {
        let Some(index) = key.strip_prefix("GIT_CONFIG_KEY_") else {
            continue;
        };
        if value != name {
            continue;
        }
        let Some(setting) = env.get(&format!("GIT_CONFIG_VALUE_{index}")) else {
            continue;
        };
        let cleaned: String = setting
            .trim()
            .chars()
            .map(|ch| if ch.is_control() { ' ' } else { ch })
            .collect();
        let cleaned = cleaned.trim();
        if !cleaned.is_empty() {
            return cleaned.to_owned();
        }
    }
    fallback.to_owned()
}

fn config_quote(value: &str) -> String {
    let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

fn helper_config(env: &BTreeMap<String, String>) -> String {
    let name = config_value(env, "user.name", "Nacho");
    let email = config_value(env, "user.email", "nacho@local");
    format!(
        "[user]\n\tname = {}\n\temail = {}\n[init]\n\tdefaultBranch = main\n[push]\n\tautoSetupRemote = true\n",
        config_quote(&name),
        config_quote(&email)
    )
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
    let config = format!("{base}/gitconfig");
    let wrapper = format!("{base}/bin/git");
    client::write_file(host, cfg, sandbox_id, &helper, &access.helper_source).await?;
    let hook_body = "#!/bin/sh\nexec python3 \"$NACHO_GIT_HELPER_PATH\" pre-push \"$@\"\n";
    client::write_file(host, cfg, sandbox_id, &hook, hook_body).await?;
    let config_body = helper_config(&access.env);
    client::write_file(host, cfg, sandbox_id, &config, &config_body).await?;
    client::write_file(host, cfg, sandbox_id, &wrapper, GIT_WRAPPER).await?;
    let command = format!("chmod 700 '{helper}' '{hook}' '{wrapper}'");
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
    fn chunk_batches_respect_byte_and_file_limits() {
        let paths = vec!["a".to_owned(), "b".to_owned(), "c".to_owned()];
        let fingerprints = BTreeMap::from([
            (
                "a".to_owned(),
                FileFingerprint {
                    sha256: "a".to_owned(),
                    size: SYNC_CHUNK_BYTES,
                },
            ),
            (
                "b".to_owned(),
                FileFingerprint {
                    sha256: "b".to_owned(),
                    size: 1,
                },
            ),
            (
                "c".to_owned(),
                FileFingerprint {
                    sha256: "c".to_owned(),
                    size: 1,
                },
            ),
        ]);
        let (first, next) = next_chunk_batch(&paths, &fingerprints, 0);
        assert_eq!(first, vec!["a"]);
        assert_eq!(next, 1);
        let (second, next) = next_chunk_batch(&paths, &fingerprints, next);
        assert_eq!(second, vec!["b", "c"]);
        assert_eq!(next, 3);
    }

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

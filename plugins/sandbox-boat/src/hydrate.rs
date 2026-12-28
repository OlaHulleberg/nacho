use std::collections::BTreeMap;
use std::path::Path;

use nacho_boat_client::ownership::digest;
use nacho_contracts::workspace_git::WorkspaceGitAccessRes;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::bootstrap::BootstrapFile;
use crate::client::BoatCommandRes;
use crate::host::HostError;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct BoatSessionState {
    pub sandbox_id: String,
    #[serde(default)]
    pub generation: u64,
    #[serde(default)]
    pub machine_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub planned_resize: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hydrated: bool,
    #[serde(default)]
    pub workspace_v2_ready: bool,
    #[serde(default)]
    pub workspaced_version: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workspaced_capabilities: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub hydrated_repo: String,
    #[serde(default)]
    pub owner_epoch: u64,
    #[serde(default)]
    pub owner_seq: u64,
    #[serde(default)]
    pub owner_boot: String,
    #[serde(default)]
    pub helper_version: String,
    #[serde(default)]
    pub helper_signature: String,
    #[serde(default)]
    pub gh_bridge_revision: String,
    #[serde(default)]
    pub verified_at_ms: u64,
    #[serde(default)]
    pub archive_after_ms: Option<u64>,
}

pub(crate) const GIT_WRAPPER: &str = r#"#!/bin/sh
if [ "${1:-}" = "remote" ] && [ -n "${NACHO_GIT_PROXY_BASE:-}" ]; then
  helper_bin=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
  exec python3 "$helper_bin/git-remote" "$@"
fi
if [ -n "${NACHO_GIT_HELPER_PATH:-}" ] && [ "${NACHO_GIT_SKIP_INTENT:-}" != "1" ]; then
  is_push=0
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
      push)
        is_push=1
        break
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
  if [ "$is_push" = "1" ]; then
    hooks_dir="$(dirname "$NACHO_GIT_HELPER_PATH")/hooks"
    if [ -d "$hooks_dir" ]; then
      exec /usr/bin/git -c core.hooksPath="$hooks_dir" "$@"
    fi
  fi
  if [ "$is_commit" = "1" ] && [ -n "${NACHO_GIT_COAUTHOR_TRAILER:-}" ]; then
    exec python3 "$NACHO_GIT_HELPER_PATH" commit "$@"
  fi
fi
exec /usr/bin/git "$@"
"#;
pub(crate) const PRE_PUSH_HOOK: &str = r#"#!/bin/sh
input=$(mktemp) || exit 1
cat >"$input"
status=0
local_hooks=$(git config --local --get core.hooksPath 2>/dev/null || true)
if [ -n "$local_hooks" ]; then
  if [ "${local_hooks#/}" != "$local_hooks" ]; then
    hook_dir="$local_hooks"
  else
    repo_root=$(git rev-parse --show-toplevel 2>/dev/null || pwd)
    hook_dir="$repo_root/$local_hooks"
  fi
else
  git_dir=$(git rev-parse --git-dir 2>/dev/null || true)
  if [ -z "$git_dir" ]; then
    hook_dir=""
  elif [ "${git_dir#/}" != "$git_dir" ]; then
    hook_dir="$git_dir/hooks"
  else
    repo_root=$(git rev-parse --show-toplevel 2>/dev/null || pwd)
    hook_dir="$repo_root/$git_dir/hooks"
  fi
fi
if [ -n "$hook_dir" ] && [ -x "$hook_dir/pre-push" ] && [ "$hook_dir/pre-push" != "$0" ]; then
  "$hook_dir/pre-push" "$@" <"$input" || status=$?
fi
if [ "$status" -eq 0 ] && [ -n "${NACHO_GIT_HELPER_PATH:-}" ] && [ "${NACHO_GIT_SKIP_INTENT:-}" != "1" ]; then
  python3 "$NACHO_GIT_HELPER_PATH" pre-push "$@" <"$input" || status=$?
fi
rm -f "$input"
exit "$status"
"#;
pub(crate) const GIT_REMOTE_WRAPPER: &str = r#"import os
import subprocess
import sys

base = os.environ.get("NACHO_GIT_PROXY_BASE", "").strip().rstrip("/")
if not base:
    sys.exit(subprocess.run(["/usr/bin/git", *sys.argv[1:]]).returncode)
result = subprocess.run(
    ["/usr/bin/git", *sys.argv[1:]],
    stdout=subprocess.PIPE,
    text=True,
    errors="replace",
)
if result.stdout:
    sys.stdout.write(result.stdout.replace(base + "/", "https://github.com/"))
sys.exit(result.returncode)
"#;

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

fn normalize_home(env: &mut BTreeMap<String, String>) {
    env.entry("CARGO_BUILD_JOBS".into())
        .or_insert_with(|| "2".into());
    env.entry("CARGO_TARGET_DIR".into())
        .or_insert_with(|| "/home/user/.nacho/target".into());
    let invalid = env
        .get("HOME")
        .map(String::as_str)
        .is_none_or(|home| home.trim().is_empty() || home.trim() == "/workspace");
    if invalid {
        env.insert("HOME".to_owned(), crate::manifest::BOAT_HOME.to_owned());
    }
}

pub(crate) fn merged_env(
    base: &BTreeMap<String, String>,
    access: Option<&WorkspaceGitAccessRes>,
) -> BTreeMap<String, String> {
    let mediated = access.is_some_and(|a| a.env.contains_key("NACHO_GIT_CAPABILITY"));
    let mut env: BTreeMap<String, String> = base
        .iter()
        .filter(|(key, _)| {
            !key.starts_with("NACHO_HYDRATE_")
                && !matches!(
                    key.as_str(),
                    "NACHO_GIT_REMOTE_URL" | "NACHO_GIT_CANONICAL_URL"
                )
                && (!mediated || !conflicting_git_var(key))
        })
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    if let Some(access) = access {
        env.extend(access.env.clone());
    }
    if mediated
        && let Some(system) = env.get("GIT_CONFIG_SYSTEM").cloned()
        && let Some(parent) = Path::new(&system).parent()
    {
        let global = parent.join("globalconfig");
        env.insert(
            "GIT_CONFIG_GLOBAL".to_owned(),
            global.to_string_lossy().into_owned(),
        );
    }
    normalize_home(&mut env);
    env
}

fn clean_config_value(raw: &str) -> String {
    raw.trim()
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect::<String>()
        .trim()
        .to_owned()
}

fn config_identity(env: &BTreeMap<String, String>) -> (String, String) {
    let mut name = env
        .get("NACHO_GIT_USER_NAME")
        .map(|value| clean_config_value(value))
        .filter(|value| !value.is_empty());
    let mut email = env
        .get("NACHO_GIT_USER_EMAIL")
        .map(|value| clean_config_value(value))
        .filter(|value| !value.is_empty());
    if name.is_none() || email.is_none() {
        for (key, value) in env {
            let Some(index) = key.strip_prefix("GIT_CONFIG_KEY_") else {
                continue;
            };
            if value != "user.name" && value != "user.email" {
                continue;
            }
            let Some(setting) = env.get(&format!("GIT_CONFIG_VALUE_{index}")) else {
                continue;
            };
            let setting = clean_config_value(setting);
            if setting.is_empty() {
                continue;
            }
            if value == "user.name" && name.is_none() {
                name = Some(setting);
            } else if value == "user.email" && email.is_none() {
                email = Some(setting);
            }
        }
    }
    (
        name.unwrap_or_else(|| "Nacho".to_owned()),
        email.unwrap_or_else(|| "nacho@local".to_owned()),
    )
}

fn config_quote(value: &str) -> String {
    let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

fn helper_configs(env: &BTreeMap<String, String>) -> (String, String) {
    let (name, email) = config_identity(env);
    let user = format!(
        "[user]\n\tname = {}\n\temail = {}\n",
        config_quote(&name),
        config_quote(&email)
    );
    let system =
        format!("{user}[init]\n\tdefaultBranch = main\n[push]\n\tautoSetupRemote = true\n");
    (system, user)
}

fn helper_signature(
    version: &str,
    source: &str,
    system_config: &str,
    global_config: &str,
) -> String {
    digest(
        json!({
            "version": version,
            "source": source,
            "system_config": system_config,
            "global_config": global_config,
            "wrapper": GIT_WRAPPER,
            "pre_push": PRE_PUSH_HOOK,
            "remote_wrapper": GIT_REMOTE_WRAPPER,
        })
        .to_string()
        .as_bytes(),
    )
}

pub(crate) struct PendingHelperInstall {
    pub version: String,
    pub signature: String,
    pub dirs: Vec<(String, u32)>,
    pub files: Vec<BootstrapFile>,
}

pub(crate) fn pending_helper_install(
    access: &WorkspaceGitAccessRes,
    session: &BoatSessionState,
) -> Result<Option<PendingHelperInstall>, HostError> {
    let version = access.helper_version.trim();
    if version.is_empty() || access.helper_source.is_empty() {
        return Ok(None);
    }
    let (system_config, global_config) = helper_configs(&access.env);
    let signature = helper_signature(
        version,
        &access.helper_source,
        &system_config,
        &global_config,
    );
    if session.helper_signature == signature {
        return Ok(None);
    }
    if !version
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
        || matches!(version, "." | "..")
    {
        return Err(HostError::new(
            "boat_workspace",
            "Invalid Git helper version",
        ));
    }
    let base = format!("/tmp/nacho-git/{version}");
    Ok(Some(PendingHelperInstall {
        version: version.to_owned(),
        signature,
        dirs: vec![
            (base.clone(), 0o700),
            (format!("{base}/bin"), 0o700),
            (format!("{base}/hooks"), 0o700),
        ],
        files: [
            ("git_access.py", access.helper_source.clone()),
            ("hooks/pre-push", PRE_PUSH_HOOK.to_owned()),
            ("gitconfig", system_config),
            ("globalconfig", global_config),
            ("bin/git", GIT_WRAPPER.to_owned()),
            ("bin/git-remote", GIT_REMOTE_WRAPPER.to_owned()),
        ]
        .into_iter()
        .map(|(name, content)| BootstrapFile {
            path: format!("{base}/{name}"),
            mode: 0o700,
            content,
        })
        .collect(),
    }))
}

pub(crate) fn checked_output(output: BoatCommandRes) -> Result<String, HostError> {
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

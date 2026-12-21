use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use tokio::process::Command;

const MAX_ENV_ENTRIES: usize = 64;
const MAX_ENV_BYTES: usize = 128 * 1024;
const MAX_HELPER_BYTES: usize = 128 * 1024;

#[derive(Debug, Clone, Deserialize)]
pub struct HelperReq {
    pub version: String,
    pub source: String,
}

fn valid_version(version: &str) -> bool {
    !version.is_empty()
        && version.len() <= 64
        && version
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
        && version != "."
        && version != ".."
}

fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 128
        && key
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
}

pub fn validate_env(env: &BTreeMap<String, String>) -> Result<(), String> {
    if env.len() > MAX_ENV_ENTRIES {
        return Err("git environment exceeds entry limit".to_owned());
    }
    let mut total = 0_usize;
    for (key, value) in env {
        if !valid_key(key) || value.contains('\0') {
            return Err("invalid git environment entry".to_owned());
        }
        total = total.saturating_add(key.len()).saturating_add(value.len());
    }
    if total > MAX_ENV_BYTES {
        return Err("git environment exceeds size limit".to_owned());
    }
    Ok(())
}

pub fn validate_helper(helper: Option<&HelperReq>) -> Result<(), String> {
    let Some(helper) = helper else {
        return Ok(());
    };
    if !valid_version(&helper.version)
        || helper.source.is_empty()
        || helper.source.len() > MAX_HELPER_BYTES
        || helper.source.contains('\0')
    {
        return Err("invalid git helper payload".to_owned());
    }
    Ok(())
}

pub fn helper_dir(helper: &HelperReq) -> PathBuf {
    Path::new("/tmp/nacho-git").join(&helper.version)
}

const GIT_WRAPPER: &str = r#"#!/bin/sh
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
const PRE_PUSH_HOOK: &str = r#"#!/bin/sh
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
const GIT_REMOTE_WRAPPER: &str = r#"import os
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

fn write_private(path: &Path, content: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|err| err.to_string())?;
    }
    fs::write(path, content).map_err(|err| err.to_string())?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
        .map_err(|err| err.to_string())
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
    let direct_name = env
        .get("NACHO_GIT_USER_NAME")
        .map(|value| clean_config_value(value))
        .filter(|value| !value.is_empty());
    let direct_email = env
        .get("NACHO_GIT_USER_EMAIL")
        .map(|value| clean_config_value(value))
        .filter(|value| !value.is_empty());
    let mut name = direct_name;
    let mut email = direct_email;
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
    let system = format!(
        "{user}[init]\n\tdefaultBranch = main\n[push]\n\tautoSetupRemote = true\n"
    );
    (system, user)
}

pub fn install_helper(
    helper: Option<&HelperReq>,
    env: &BTreeMap<String, String>,
) -> Result<(), String> {
    let Some(helper) = helper else {
        return Ok(());
    };
    validate_helper(Some(helper))?;
    let dir = helper_dir(helper);
    let helper_path = dir.join("git_access.py");
    let hook_path = dir.join("hooks").join("pre-push");
    let config_path = dir.join("gitconfig");
    let global_path = dir.join("globalconfig");
    let wrapper_path = dir.join("bin").join("git");
    let remote_wrapper_path = dir.join("bin").join("git-remote");
    let hook = PRE_PUSH_HOOK;
    let (system_config, global_config) = helper_configs(env);
    let current = |path: &Path| fs::read_to_string(path).ok();
    if current(&helper_path).as_deref() == Some(helper.source.as_str())
        && current(&hook_path).as_deref() == Some(hook)
        && current(&config_path).as_deref() == Some(system_config.as_str())
        && current(&global_path).as_deref() == Some(global_config.as_str())
        && current(&wrapper_path).as_deref() == Some(GIT_WRAPPER)
        && current(&remote_wrapper_path).as_deref() == Some(GIT_REMOTE_WRAPPER)
    {
        return Ok(());
    }
    fs::create_dir_all(dir.join("hooks")).map_err(|err| err.to_string())?;
    fs::create_dir_all(dir.join("bin")).map_err(|err| err.to_string())?;
    write_private(&helper_path, &helper.source)?;
    write_private(&hook_path, hook)?;
    write_private(&config_path, &system_config)?;
    write_private(&global_path, &global_config)?;
    write_private(&wrapper_path, GIT_WRAPPER)?;
    write_private(&remote_wrapper_path, GIT_REMOTE_WRAPPER)?;
    Ok(())
}

pub fn global_config(env: &BTreeMap<String, String>) -> Option<PathBuf> {
    let system = env.get("GIT_CONFIG_SYSTEM")?;
    let path = Path::new(system).parent()?.join("globalconfig");
    path.is_file().then_some(path)
}

pub fn bin_dir(env: &BTreeMap<String, String>) -> Option<PathBuf> {
    let helper = env.get("NACHO_GIT_HELPER_PATH")?;
    let dir = Path::new(helper).parent()?.join("bin");
    dir.is_dir().then_some(dir)
}

fn conflicting(name: &str) -> bool {
    matches!(
        name,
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
    ) || name.starts_with("GIT_CONFIG_KEY_")
        || name.starts_with("GIT_CONFIG_VALUE_")
}

fn forbidden_override(key: &str) -> bool {
    matches!(
        key,
        "GIT_CONFIG"
            | "GIT_CONFIG_PARAMETERS"
            | "GIT_CONFIG_GLOBAL"
            | "GIT_CONFIG_NOSYSTEM"
            | "GIT_ASKPASS"
            | "SSH_ASKPASS"
            | "GIT_SSH"
            | "GIT_SSH_COMMAND"
            | "GIT_CREDENTIAL_HELPER"
    )
}

pub fn apply_env(command: &mut Command, env: &BTreeMap<String, String>) {
    let mediated = env.contains_key("NACHO_GIT_CAPABILITY");
    if mediated {
        clear_conflicting_env(command);
        command.env("GIT_TERMINAL_PROMPT", "0");
    }
    for (key, value) in env {
        if mediated && forbidden_override(key) {
            continue;
        }
        command.env(key, value);
    }
    if mediated
        && let Some(global) = global_config(env)
    {
        command.env("GIT_CONFIG_GLOBAL", global);
    }
}

fn clear_conflicting_env(command: &mut Command) {
    let inherited: Vec<String> = std::env::vars().map(|(key, _)| key).collect();
    for key in inherited {
        if conflicting(&key) {
            command.env_remove(key);
        }
    }
}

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

fn write_private(path: &Path, content: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|err| err.to_string())?;
    }
    fs::write(path, content).map_err(|err| err.to_string())?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
        .map_err(|err| err.to_string())
}

pub fn install_helper(helper: Option<&HelperReq>) -> Result<(), String> {
    let Some(helper) = helper else {
        return Ok(());
    };
    validate_helper(Some(helper))?;
    let dir = helper_dir(helper);
    let helper_path = dir.join("git_access.py");
    let hook_path = dir.join("hooks").join("pre-push");
    let config_path = dir.join("gitconfig");
    let existing = fs::read_to_string(&helper_path).ok();
    if existing.as_deref() == Some(helper.source.as_str())
        && hook_path.exists()
        && config_path.exists()
    {
        return Ok(());
    }
    fs::create_dir_all(dir.join("hooks")).map_err(|err| err.to_string())?;
    write_private(&helper_path, &helper.source)?;
    let hook = "#!/bin/sh\nexec python3 \"$NACHO_GIT_HELPER_PATH\" pre-push \"$@\"\n";
    write_private(&hook_path, hook)?;
    write_private(
        &config_path,
        "[user]\n\tname = Nacho\n\temail = nacho@local\n[push]\n\tautoSetupRemote = true\n",
    )?;
    Ok(())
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
}

fn clear_conflicting_env(command: &mut Command) {
    let inherited: Vec<String> = std::env::vars().map(|(key, _)| key).collect();
    for key in inherited {
        if conflicting(&key) {
            command.env_remove(key);
        }
    }
}

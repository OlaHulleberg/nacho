use std::process::Stdio;
use std::time::Duration;

use futures_util::future::join_all;
use nacho_contracts::acp_remote::{
    AcpHarnessProfile, AcpProxyInstalledVersion, AcpProxyUpdateReq, AcpProxyUpdateRes,
    AcpProxyVersionsCheckReq, AcpProxyVersionsCheckRes,
};
use tokio::process::Command;

use crate::auth::{binary_exists_with, extended_path_with, resolve_binary_with};
use crate::auth_parse::strip_ansi;
use crate::probe_cache::VersionCacheKey;
use crate::probe_pool::binary_fingerprint;
use crate::readiness;
use crate::state::ProxyState;

const VERSION_PROBE_TIMEOUT_SECS: u64 = 5;
const UPDATE_TIMEOUT_SECS: u64 = 180;
const MAX_OUTPUT_BYTES: usize = 4_096;

#[derive(Debug)]
pub(crate) enum UpdateError {
    Busy,
    Failed(String),
}

impl From<String> for UpdateError {
    fn from(message: String) -> Self {
        Self::Failed(message)
    }
}

impl axum::response::IntoResponse for UpdateError {
    fn into_response(self) -> axum::response::Response {
        use axum::http::StatusCode;
        let (status, message) = match self {
            Self::Busy => (StatusCode::CONFLICT, "Harness is busy".to_owned()),
            Self::Failed(message) => (StatusCode::BAD_REQUEST, message),
        };
        (status, axum::Json(serde_json::json!({"error": message}))).into_response()
    }
}

pub(crate) async fn check_versions(
    state: &ProxyState,
    req: &AcpProxyVersionsCheckReq,
) -> AcpProxyVersionsCheckRes {
    let futures = req
        .harnesses
        .iter()
        .map(|harness| check_version(state, harness));
    let versions = join_all(futures).await;
    AcpProxyVersionsCheckRes { versions }
}

async fn check_version(
    state: &ProxyState,
    harness: &AcpHarnessProfile,
) -> AcpProxyInstalledVersion {
    let guard = readiness::ready_command(state, harness).await;
    let mut probe = probe_harness_version(state, harness).await;
    if let Err(detail) = guard {
        probe.detail = Some(detail);
    }
    probe
}

pub(crate) async fn probe_harness_version(
    state: &ProxyState,
    harness: &AcpHarnessProfile,
) -> AcpProxyInstalledVersion {
    let extra = &harness.launch.extra_path_dirs;
    if !binary_exists_with(&harness.command, extra) {
        return AcpProxyInstalledVersion {
            harness_id: harness.id.clone(),
            installed: false,
            version: None,
            detail: Some("Not installed".to_owned()),
        };
    }
    let default_args = ["--version".to_owned()];
    let args = harness
        .update
        .as_ref()
        .filter(|spec| !spec.version_args.is_empty())
        .map_or(&default_args[..], |spec| spec.version_args.as_slice());
    let cache_key = VersionCacheKey {
        harness_id: harness.id.clone(),
        binary: binary_fingerprint(&harness.command, extra),
        args: args.to_vec(),
    };
    if let Some(cached) = state.probe_cache.get_version(&cache_key).await {
        return cached;
    }
    let mut cmd = Command::new(resolve_binary_with(&harness.command, extra));
    cmd.args(args)
        .env("PATH", extended_path_with(extra))
        .env("NO_COLOR", "1")
        .env("CI", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    match tokio::time::timeout(Duration::from_secs(VERSION_PROBE_TIMEOUT_SECS), cmd.output()).await
    {
        Ok(Ok(out)) => {
            let result = interpret_version_output(&harness.id, &out);
            if result.version.is_some() || (out.status.success() && readiness::minimum(harness).is_none()) {
                state
                    .probe_cache
                    .put_version(cache_key, result.clone())
                    .await;
            }
            result
        }
        Ok(Err(err)) => AcpProxyInstalledVersion {
            harness_id: harness.id.clone(),
            installed: true,
            version: None,
            detail: Some(format!("Version probe failed: {err}")),
        },
        Err(_) => AcpProxyInstalledVersion {
            harness_id: harness.id.clone(),
            installed: true,
            version: None,
            detail: Some("Version probe timed out".to_owned()),
        },
    }
}

fn interpret_version_output(
    harness_id: &str,
    out: &std::process::Output,
) -> AcpProxyInstalledVersion {
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let clean = strip_ansi(&combined);
    let version = extract_semver(&clean);
    let detail = first_line(&clean);
    AcpProxyInstalledVersion {
        harness_id: harness_id.to_owned(),
        installed: true,
        version,
        detail,
    }
}

pub(crate) async fn update_harness(
    state: &ProxyState,
    req: &AcpProxyUpdateReq,
) -> Result<AcpProxyUpdateRes, UpdateError> {
    let update_cmd = req
        .harness
        .update
        .as_ref()
        .and_then(|spec| spec.update_command.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Harness does not declare an update command".to_owned())?;
    run_install_or_update(state, &req.harness, update_cmd).await
}

pub(crate) async fn run_install_or_update(
    state: &ProxyState,
    harness: &AcpHarnessProfile,
    command: &str,
) -> Result<AcpProxyUpdateRes, UpdateError> {
    let _guard = state
        .command_lock(&harness.command)
        .try_write_owned()
        .map_err(|_| UpdateError::Busy)?;
    Ok(run_locked(state, harness, command).await?)
}

pub(crate) async fn run_locked(
    state: &ProxyState,
    harness: &AcpHarnessProfile,
    command: &str,
) -> Result<AcpProxyUpdateRes, String> {
    state
        .evict_all_for_upgrade(&harness.id, &harness.command)
        .await;
    let output = run_update_shell(harness, command).await;
    state
        .evict_all_for_upgrade(&harness.id, &harness.command)
        .await;
    let tail = output?;
    let probed = probe_harness_version(state, harness).await;
    if let Some(min) = readiness::minimum(harness) {
        readiness::verify(probed.version.as_deref(), min)?;
    }
    Ok(AcpProxyUpdateRes {
        harness_id: harness.id.clone(),
        installed: probed.installed,
        installed_version: probed.version,
        detail: probed.detail,
        output: (!tail.is_empty()).then_some(tail),
    })
}

async fn run_update_shell(harness: &AcpHarnessProfile, update_cmd: &str) -> Result<String, String> {
    let mut cmd = Command::new("sh");
    cmd.args(["-lc", update_cmd])
        .env("PATH", extended_path_with(&harness.launch.extra_path_dirs))
        .env("NONINTERACTIVE", "1")
        .env("CI", "1")
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(UPDATE_TIMEOUT_SECS), cmd.output())
        .await
        .map_err(|_| format!("Updating `{}` timed out", harness.label))?
        .map_err(|err| format!("Failed starting updater for `{}`: {err}", harness.label))?;
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let clean = strip_ansi(&combined);
    let tail = tail_utf8(&clean, MAX_OUTPUT_BYTES);
    if !output.status.success() {
        let msg = last_error_line(&tail)
            .unwrap_or_else(|| format!("Updater exited with {}", output.status));
        return Err(msg);
    }
    Ok(tail)
}

pub(crate) fn extract_semver(text: &str) -> Option<String> {
    for raw in text.split_whitespace() {
        for part in raw.split(['/', '=', ':']) {
            if let Some(found) = parse_semver_token(part) {
                return Some(found);
            }
        }
    }
    None
}

fn parse_semver_token(raw: &str) -> Option<String> {
    let trimmed = raw.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '.' && c != '-');
    let without_v = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .filter(|rest| rest.as_bytes().first().is_some_and(u8::is_ascii_digit))
        .unwrap_or(trimmed);
    let core = without_v.split('+').next().unwrap_or(without_v);
    let (nums, pre) = match core.split_once('-') {
        Some((n, p)) if !p.is_empty() => (n, Some(p)),
        Some(_) => return None,
        None => (core, None),
    };
    let mut parts = nums.split('.');
    let major = parts.next().filter(|s| is_digits(s))?;
    let minor = parts.next().filter(|s| is_digits(s))?;
    let patch = parts.next().filter(|s| is_digits(s))?;
    if parts.next().is_some() {
        return None;
    }
    if let Some(pre_str) = pre {
        if !is_valid_prerelease(pre_str) {
            return None;
        }
        return Some(format!("{major}.{minor}.{patch}-{pre_str}"));
    }
    Some(format!("{major}.{minor}.{patch}"))
}

fn is_digits(part: &str) -> bool {
    !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit())
}

fn is_valid_prerelease(pre: &str) -> bool {
    pre.split('.').all(|seg| {
        !seg.is_empty()
            && seg
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

fn tail_utf8(input: &str, max_bytes: usize) -> String {
    let trimmed = input.trim();
    if trimmed.len() <= max_bytes {
        return trimmed.to_owned();
    }
    let mut start = trimmed.len().saturating_sub(max_bytes);
    while start < trimmed.len() && !trimmed.is_char_boundary(start) {
        start += 1;
    }
    trimmed[start..].trim_start().to_owned()
}

fn first_line(text: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| line.chars().take(120).collect())
}

fn last_error_line(text: &str) -> Option<String> {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    lines
        .iter()
        .rev()
        .copied()
        .find(|line| {
            let lower = line.to_ascii_lowercase();
            lower.contains("error")
                || lower.contains("failed")
                || lower.contains("denied")
                || lower.contains("not found")
        })
        .or_else(|| lines.last().copied())
        .map(|line| line.chars().take(160).collect())
}

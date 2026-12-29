use serde::{Deserialize, Serialize};

use serde_json::{Value, json};

use crate::api::{BoatAcpConfig, report_status};
use crate::host::{Host, HostError};
use nacho_boat_client::http::{BoatCall, request_json};

pub(crate) const PROXY_RELEASE_BASE: &str =
    "https://github.com/OlaHulleberg/nacho/releases/download/acp-proxy-latest";
const PROXY_BINARY_ASSET_PREFIX: &str = "nacho-acp-proxy-linux";
const PROXY_CHECKSUMS_FILE: &str = "SHA256SUMS";

const DEPLOY_SECONDS: u64 = 270;
pub(crate) const DEPLOY_TIMEOUT_MS: u64 = (DEPLOY_SECONDS + 30) * 1000;

pub(crate) const MIN_PROXY_API: u32 = 17;

pub(crate) const DEPLOY_COMMAND: &str = concat!(
    "exec python3 -I - <<'NACHO_DEPLOY'\n",
    include_str!("../deploy/release.py"),
    include_str!("../deploy/supervisor.py"),
    include_str!("drain.py"),
    include_str!("../deploy/activate.py"),
    "atexit.unregister(abort_drain)\n",
    "NACHO_DEPLOY\n"
);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Identity {
    ok: bool,
    pub version: String,
    pub build_id: String,
    instance_generation: String,
    pub proxy_api: u32,
}

impl Identity {
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        let id: Self = serde_json::from_str(raw).ok()?;
        (id.ok
            && id.proxy_api >= MIN_PROXY_API
            && !id.version.trim().is_empty()
            && !id.build_id.trim().is_empty()
            && !id.instance_generation.trim().is_empty())
        .then_some(id)
    }

    pub(crate) fn mismatch_summary(&self, live: &Self) -> String {
        let expected_gen: String = self.instance_generation.chars().take(12).collect();
        let live_gen: String = live.instance_generation.chars().take(12).collect();
        format!(
            "expected v{}/{} (api {}, gen {}), got v{}/{} (api {}, gen {})",
            self.version,
            self.build_id,
            self.proxy_api,
            expected_gen,
            live.version,
            live.build_id,
            live.proxy_api,
            live_gen,
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProxyInstallSpec {
    pub binary_url: String,
    pub checksums_url: Option<String>,
    pub expected_sha256: Option<String>,
}

pub(crate) struct EnsureProxyOpts<'a> {
    pub sandbox_id: &'a str,
    pub release: Option<&'a crate::release::Release>,
    pub idle_secs: u64,
    pub defer_if_busy: bool,
    pub session_id: Option<&'a str>,
}

pub(crate) fn deployment_config(
    cfg: &BoatAcpConfig,
    opts: &EnsureProxyOpts<'_>,
) -> Result<Value, HostError> {
    let spec = resolve_install_spec(cfg)?;
    Ok(json!({
        "binary_url": spec.binary_url,
        "expected_sha256": spec.expected_sha256,
        "checksums_url": spec.checksums_url,
        "minimum": MIN_PROXY_API,
        "port": cfg.proxy_port,
        "idle": opts.idle_secs,
        "defer_if_busy": opts.defer_if_busy,
        "release": opts.release,
    }))
}

pub(crate) async fn ensure_proxy_ready<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    opts: &EnsureProxyOpts<'_>,
) -> Result<Identity, HostError> {
    report_status(
        host,
        cfg,
        opts.session_id,
        "Checking Nacho agent runtime on Boat.dev...",
    )
    .await;
    let body = json!({
        "command": DEPLOY_COMMAND,
        "env": {
            "NACHO_ACP_TOKEN": cfg.proxy_token.trim(),
            "NACHO_ACP_DEPLOY": deployment_config(cfg, opts)?.to_string(),
        },
        "timeoutSeconds": DEPLOY_SECONDS,
    });
    let res: Value = request_json(
        host,
        cfg,
        BoatCall {
            idem_key: None,
            method: "POST",
            path: &format!("/sandboxes/{}/commands", opts.sandbox_id),
            body: Some(body),
            timeout_ms: Some(DEPLOY_TIMEOUT_MS),
        },
    )
    .await?;
    if res["exitCode"] == 75 && opts.defer_if_busy {
        return Err(HostError::new(
            "boat_acp_busy",
            "Proxy is busy. Retry when idle.",
        ));
    }
    if res["exitCode"] != 0 || res["timedOut"] == true {
        let detail = extract_cmd_error(&res);
        let code = if detail.contains("upgrade rolled back") {
            "boat_acp_upgrade_rolled_back"
        } else {
            "boat_acp_install"
        };
        return Err(HostError::new(
            code,
            format!("Boat.dev proxy deployment failed: {detail}"),
        ));
    }
    res["stdout"]
        .as_str()
        .and_then(Identity::parse)
        .ok_or_else(|| {
            HostError::new(
                "boat_acp_proxy_start",
                "Missing authenticated loopback proxy identity",
            )
        })
}

pub(crate) fn resolve_install_spec(cfg: &BoatAcpConfig) -> Result<ProxyInstallSpec, HostError> {
    let binary_url = match effective_binary_url(cfg) {
        Some(url) => validate_http_url(&url, "proxy_binary_url")?,
        None => format!("{PROXY_RELEASE_BASE}/{PROXY_BINARY_ASSET_PREFIX}-{{arch}}"),
    };
    let expected_sha256 = match effective_binary_sha256(cfg) {
        Some(raw) => Some(validate_sha256(&raw)?),
        None => None,
    };
    let checksums_url = match effective_checksums_url(cfg) {
        Some(url) => Some(validate_http_url(&url, "proxy_checksums_url")?),
        None if expected_sha256.is_some() => None,
        None => Some(derive_checksums_url(&binary_url)),
    };
    Ok(ProxyInstallSpec {
        binary_url,
        checksums_url,
        expected_sha256,
    })
}

pub(crate) fn managed(cfg: &BoatAcpConfig) -> bool {
    effective_binary_url(cfg).is_none()
        && effective_binary_sha256(cfg).is_none()
        && effective_checksums_url(cfg).is_none()
}

fn effective_binary_url(cfg: &BoatAcpConfig) -> Option<String> {
    cfg.proxy_binary_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| native_env("NACHO_ACP_PROXY_URL"))
}

fn effective_binary_sha256(cfg: &BoatAcpConfig) -> Option<String> {
    cfg.proxy_binary_sha256
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| native_env("NACHO_ACP_PROXY_SHA256"))
}

fn effective_checksums_url(cfg: &BoatAcpConfig) -> Option<String> {
    cfg.proxy_checksums_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| native_env("NACHO_ACP_PROXY_CHECKSUMS_URL"))
}

fn validate_http_url(raw: &str, field: &str) -> Result<String, HostError> {
    let trimmed = raw.trim();
    let valid_scheme = trimmed.starts_with("https://") || trimmed.starts_with("http://");
    let safe_chars = trimmed.chars().all(|c| {
        !c.is_control()
            && !c.is_whitespace()
            && !matches!(c, '\'' | '"' | '`' | '$' | ';' | '\\' | '|')
    });
    if !valid_scheme || !safe_chars {
        return Err(HostError::new(
            "boat_acp_install_config",
            format!("Invalid {field}: must be an http(s) URL without shell metacharacters"),
        ));
    }
    Ok(trimmed.to_owned())
}

fn validate_sha256(raw: &str) -> Result<String, HostError> {
    let lowered = raw.trim().to_ascii_lowercase();
    if lowered.len() == 64 && lowered.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(lowered);
    }
    Err(HostError::new(
        "boat_acp_install_config",
        "Invalid proxy_binary_sha256: expected a 64-character hexadecimal SHA-256 digest",
    ))
}

fn derive_checksums_url(binary_url: &str) -> String {
    let without_frag = binary_url.split('#').next().unwrap_or(binary_url);
    let base = without_frag.split('?').next().unwrap_or(without_frag);
    let scheme_end = base.find("://").map_or(0, |idx| idx + 3);
    if let Some(slash) = base[scheme_end..].rfind('/') {
        let prefix = &base[..scheme_end + slash];
        format!("{prefix}/{PROXY_CHECKSUMS_FILE}")
    } else {
        format!("{}/{PROXY_CHECKSUMS_FILE}", base.trim_end_matches('/'))
    }
}

#[cfg(feature = "native")]
fn native_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

#[cfg(not(feature = "native"))]
fn native_env(_name: &str) -> Option<String> {
    None
}

fn extract_cmd_error(res: &Value) -> String {
    for field in ["stderr", "stdout"] {
        if let Some(text) = res.get(field).and_then(Value::as_str)
            && let Some(line) = pick_error_line(text)
        {
            return line.chars().take(220).collect();
        }
    }
    let code = res.get("exitCode").and_then(Value::as_i64).unwrap_or(1);
    format!("installer exited with code {code}")
}

fn pick_error_line(text: &str) -> Option<&str> {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    lines
        .iter()
        .rev()
        .copied()
        .find(|line| {
            let lower = line.to_ascii_lowercase();
            lower.contains("error")
                || lower.contains("failed")
                || lower.contains("mismatch")
                || lower.contains("killed")
                || lower.contains("denied")
                || lower.contains("not found")
        })
        .or_else(|| lines.last().copied())
}

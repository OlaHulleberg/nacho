use std::collections::BTreeMap;

use serde_json::{Value, json};

use crate::api::{BoatAcpConfig, BoatHttpReq, boat_json_with, report_status, shell_quote};
use crate::host::{Host, HostError};

const PROXY_RELEASE_BASE: &str =
    "https://github.com/OlaHulleberg/nacho/releases/download/acp-proxy-latest";
const PROXY_BINARY_ASSET_PREFIX: &str = "nacho-acp-proxy-linux";
const PROXY_CHECKSUMS_FILE: &str = "SHA256SUMS";

pub(crate) const MIN_PROXY_API: u32 = 15;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProxyProbe {
    Ready,
    Outdated,
    Stopped,
    Missing,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProxyInstallSpec {
    pub binary_url: String,
    pub checksums_url: Option<String>,
    pub expected_sha256: Option<String>,
}

pub(crate) struct EnsureProxyOpts<'a> {
    pub sandbox_id: &'a str,
    pub idle_secs: u64,
    pub session_id: Option<&'a str>,
    pub force_restart: bool,
}

pub(crate) async fn ensure_proxy_ready<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    opts: &EnsureProxyOpts<'_>,
) -> Result<(), HostError> {
    let state = probe_proxy(host, cfg, opts.sandbox_id).await?;
    if state == ProxyProbe::Ready && !opts.force_restart {
        return Ok(());
    }
    if matches!(state, ProxyProbe::Stopped | ProxyProbe::Ready) {
        if start_proxy_with_status(host, cfg, opts.sandbox_id, opts.idle_secs, opts.session_id)
            .await?
        {
            return Ok(());
        }
        install_or_update(host, cfg, opts.sandbox_id, true, opts.session_id).await?;
    } else {
        let is_update = state == ProxyProbe::Outdated;
        install_or_update(host, cfg, opts.sandbox_id, is_update, opts.session_id).await?;
    }
    if start_proxy_with_status(host, cfg, opts.sandbox_id, opts.idle_secs, opts.session_id).await?
    {
        return Ok(());
    }
    Err(HostError::new(
        "boat_acp_proxy_start",
        format!(
            "Nacho agent runtime binary installed on Boat.dev, but reported an outdated proxy_api (< {MIN_PROXY_API}) or failed to start cleanly."
        ),
    ))
}

async fn start_proxy_with_status<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    sandbox_id: &str,
    idle_secs: u64,
    session_id: Option<&str>,
) -> Result<bool, HostError> {
    let msg = "Starting Nacho agent runtime on Boat.dev...";
    report_status(host, cfg, session_id, msg).await;
    start_and_verify(host, cfg, sandbox_id, idle_secs).await
}

async fn probe_proxy<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    sandbox_id: &str,
) -> Result<ProxyProbe, HostError> {
    let port = cfg.proxy_port;
    let bin = shell_quote(&cfg.start_command);
    let mut env = BTreeMap::new();
    let has_token = !cfg.proxy_token.trim().is_empty();
    if has_token {
        env.insert(
            "NACHO_ACP_TOKEN".to_owned(),
            cfg.proxy_token.trim().to_owned(),
        );
    }
    let (curl_auth, auth_check) = if has_token {
        (
            "-H \"Authorization: Bearer $NACHO_ACP_TOKEN\"",
            "&& printf '%s' \"$H\" | grep -q '\"version\"'",
        )
    } else {
        ("", "")
    };
    let cmd = format!(
        "export PATH=\"$HOME/.local/bin:/usr/local/bin:$PATH\"; \
         H=$(curl -sf --max-time 4 {curl_auth} http://127.0.0.1:{port}/health 2>/dev/null || true); \
         API=$(printf '%s' \"$H\" | sed -n 's/.*\"proxy_api\":[[:space:]]*\\([0-9][0-9]*\\).*/\\1/p'); \
         if [ -n \"$API\" ] && [ \"$API\" -ge {MIN_PROXY_API} ] {auth_check}; then echo READY; exit 0; fi; \
         if [ -n \"$H\" ] && [ -n \"$API\" ] && [ \"$API\" -ge {MIN_PROXY_API} ]; then echo STOPPED; exit 0; fi; \
         if [ -n \"$H\" ]; then echo OUTDATED; exit 0; fi; \
         if command -v {bin} >/dev/null 2>&1 || [ -x {bin} ]; then echo STOPPED; exit 0; fi; \
         echo MISSING"
    );
    let res = run_vm_cmd(
        host,
        cfg,
        sandbox_id,
        VmCmd {
            command: &cmd,
            env,
            timeout_secs: 30,
            detached: false,
        },
    )
    .await?;
    let out = res.get("stdout").and_then(Value::as_str).unwrap_or_default();
    Ok(parse_probe(out))
}

pub(crate) fn parse_probe(stdout: &str) -> ProxyProbe {
    let trimmed = stdout.trim();
    if trimmed.contains("READY") {
        ProxyProbe::Ready
    } else if trimmed.contains("OUTDATED") {
        ProxyProbe::Outdated
    } else if trimmed.contains("STOPPED") {
        ProxyProbe::Stopped
    } else {
        ProxyProbe::Missing
    }
}

async fn install_or_update<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    sandbox_id: &str,
    is_update: bool,
    session_id: Option<&str>,
) -> Result<(), HostError> {
    let msg = if is_update {
        "Updating Nacho agent runtime on Boat.dev..."
    } else {
        "Installing Nacho agent runtime on Boat.dev..."
    };
    report_status(host, cfg, session_id, msg).await;
    let spec = resolve_install_spec(cfg)?;
    let cmd = build_install_script(&spec);
    let res = run_vm_cmd(
        host,
        cfg,
        sandbox_id,
        VmCmd {
            command: &cmd,
            env: BTreeMap::new(),
            timeout_secs: 180,
            detached: false,
        },
    )
    .await?;
    let exit_code = res.get("exitCode").and_then(Value::as_i64).unwrap_or(0);
    if exit_code == 0 {
        return Ok(());
    }
    let detail = extract_cmd_error(&res);
    Err(HostError::new(
        "boat_acp_install",
        format!("Could not install verified Nacho agent runtime on Boat.dev: {detail}"),
    ))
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

fn shell_url_expr(template: &str) -> String {
    template
        .split("{arch}")
        .map(shell_quote)
        .collect::<Vec<_>>()
        .join("\"$ARCH\"")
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

pub(crate) fn build_install_script(spec: &ProxyInstallSpec) -> String {
    let preamble = build_install_preamble();
    let bin_url_expr = shell_url_expr(&spec.binary_url);
    let digest_step = build_digest_resolution_step(spec);
    let download_verify = build_download_and_verify_step();
    let smoke_step = build_candidate_smoke_step();
    format!(
        "{preamble}\
         BIN_URL={bin_url_expr}; \
         TMP_URL=\"${{BIN_URL%%\\?*}}\"; \
         TMP_URL=\"${{TMP_URL%%#*}}\"; \
         ASSET_NAME=\"${{TMP_URL##*/}}\"; \
         {digest_step}\
         {download_verify}\
         {smoke_step}\
         mv -f \"$CANDIDATE\" \"$DEST\" || {{ echo 'error: failed to replace nacho-acp-proxy binary' >>\"$LOG\"; fail; }}; \
         rm -f \"$SUMS_FILE\""
    )
}

fn build_install_preamble() -> &'static str {
    "LOG=\"${NACHO_ACP_INSTALL_LOG:-/tmp/nacho-install.log}\"; \
     LOCK=\"${NACHO_ACP_INSTALL_LOCK:-/tmp/nacho-install.lock}\"; \
     exec 9>\"$LOCK\"; \
     if command -v flock >/dev/null 2>&1; then flock 9; fi; \
     : > \"$LOG\"; \
     export PATH=\"$HOME/.local/bin:/usr/local/bin:$PATH\"; \
     if [ -n \"${NACHO_ACP_INSTALL_DEST:-}\" ]; then \
       DEST=\"$NACHO_ACP_INSTALL_DEST\"; \
       mkdir -p \"$(dirname \"$DEST\")\"; \
     elif [ -w /usr/local/bin ]; then \
       DEST=/usr/local/bin/nacho-acp-proxy; \
     else \
       mkdir -p \"$HOME/.local/bin\"; \
       DEST=\"$HOME/.local/bin/nacho-acp-proxy\"; \
     fi; \
     CANDIDATE=\"${DEST}.candidate\"; \
     SUMS_FILE=\"${DEST}.sha256sums.$$\"; \
     cleanup() { rm -f \"$CANDIDATE\" \"$SUMS_FILE\"; }; \
     fail() { cleanup; tail -n 12 \"$LOG\" >&2; exit 1; }; \
     hash_file() { \
       if command -v sha256sum >/dev/null 2>&1; then \
         HLINE=$(sha256sum \"$1\") || return 1; \
         set -- $HLINE; printf '%s\\n' \"$1\"; \
       elif command -v shasum >/dev/null 2>&1; then \
         HLINE=$(shasum -a 256 \"$1\") || return 1; \
         set -- $HLINE; printf '%s\\n' \"$1\"; \
       else \
         echo 'error: sha256sum is required to verify nacho-acp-proxy' >>\"$LOG\"; \
         return 1; \
       fi; \
     }; \
     RAW_ARCH=$(uname -m); \
     case \"$RAW_ARCH\" in \
       x86_64|amd64) ARCH=x86_64 ;; \
       aarch64|arm64) ARCH=aarch64 ;; \
       *) echo \"error: unsupported architecture: $RAW_ARCH\" >>\"$LOG\"; fail ;; \
     esac; "
}

fn build_download_and_verify_step() -> &'static str {
    "case \"$EXPECTED_SHA\" in \
       *[!0-9a-f]*|\"\") echo \"error: missing or invalid SHA-256 digest for $ASSET_NAME\" >>\"$LOG\"; fail ;; \
     esac; \
     if [ \"${#EXPECTED_SHA}\" -ne 64 ]; then \
       echo \"error: invalid SHA-256 digest length for $ASSET_NAME\" >>\"$LOG\"; fail; \
     fi; \
     rm -f \"$CANDIDATE\"; \
     if ! curl -fsSL --connect-timeout 15 --max-time 120 \"$BIN_URL\" -o \"$CANDIDATE\" 2>>\"$LOG\"; then \
       echo \"error: failed to download nacho-acp-proxy from $BIN_URL\" >>\"$LOG\"; fail; \
     fi; \
     if [ ! -s \"$CANDIDATE\" ]; then \
       echo 'error: downloaded nacho-acp-proxy binary is empty' >>\"$LOG\"; fail; \
     fi; \
     RAW_SHA=$(hash_file \"$CANDIDATE\") || { echo 'error: failed to hash candidate binary' >>\"$LOG\"; fail; }; \
     ACTUAL_SHA=$(printf '%s' \"$RAW_SHA\" | tr 'A-F' 'a-f'); \
     if [ \"$ACTUAL_SHA\" != \"$EXPECTED_SHA\" ]; then \
       echo \"error: SHA-256 mismatch for $ASSET_NAME (expected $EXPECTED_SHA, got $ACTUAL_SHA)\" >>\"$LOG\"; fail; \
     fi; \
     chmod 0755 \"$CANDIDATE\" || { echo 'error: failed to chmod candidate binary' >>\"$LOG\"; fail; }; "
}

fn build_digest_resolution_step(spec: &ProxyInstallSpec) -> String {
    if let Some(sha) = &spec.expected_sha256 {
        let quoted = shell_quote(sha);
        return format!("EXPECTED_SHA={quoted}; ");
    }
    let Some(sums_url) = &spec.checksums_url else {
        return "echo 'error: no SHA-256 digest or checksums URL configured' >>\"$LOG\"; fail; "
            .to_owned();
    };
    let sums_expr = shell_url_expr(sums_url);
    format!(
        "SUMS_URL={sums_expr}; \
         if ! curl -fsSL --connect-timeout 15 --max-time 60 \"$SUMS_URL\" -o \"$SUMS_FILE\" 2>>\"$LOG\"; then \
           echo \"error: failed to download SHA-256 checksums from $SUMS_URL\" >>\"$LOG\"; fail; \
         fi; \
         EXPECTED_SHA=\"\"; \
         while read -r SUM_HASH SUM_FILE || [ -n \"$SUM_HASH\" ]; do \
           SUM_FILE=$(printf '%s' \"$SUM_FILE\" | tr -d '\\r'); \
           SUM_FILE=\"${{SUM_FILE#\\*}}\"; \
           SUM_FILE=\"${{SUM_FILE#./}}\"; \
           SUM_BASE=\"${{SUM_FILE##*/}}\"; \
           if [ \"$SUM_FILE\" = \"$ASSET_NAME\" ] || [ \"$SUM_BASE\" = \"$ASSET_NAME\" ]; then \
             EXPECTED_SHA=$(printf '%s' \"$SUM_HASH\" | tr 'A-F' 'a-f'); \
             break; \
           fi; \
         done < \"$SUMS_FILE\"; "
    )
}

fn build_candidate_smoke_step() -> &'static str {
    "if command -v timeout >/dev/null 2>&1; then \
       timeout 5 \"$CANDIDATE\" --version >>\"$LOG\" 2>&1 \
         || timeout 5 \"$CANDIDATE\" --help >>\"$LOG\" 2>&1 \
         || { echo 'error: candidate binary failed executable smoke test' >>\"$LOG\"; fail; }; \
     else \
       \"$CANDIDATE\" --version >>\"$LOG\" 2>&1 \
         || \"$CANDIDATE\" --help >>\"$LOG\" 2>&1 \
         || { echo 'error: candidate binary failed executable smoke test' >>\"$LOG\"; fail; }; \
     fi; "
}

async fn start_and_verify<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    sandbox_id: &str,
    idle_secs: u64,
) -> Result<bool, HostError> {
    let port = cfg.proxy_port;
    let bin = shell_quote(&cfg.start_command);
    let _ = run_vm_cmd(
        host,
        cfg,
        sandbox_id,
        VmCmd {
            command: "pkill -x nacho-acp-proxy >/dev/null 2>&1 || true",
            env: BTreeMap::new(),
            timeout_secs: 15,
            detached: false,
        },
    )
    .await;
    let launch = format!(
        "export PATH=\"$HOME/.local/bin:/usr/local/bin:$PATH\"; \
         exec {bin} --port {port} --idle-timeout {idle_secs} >/tmp/nacho-acp-proxy.log 2>&1"
    );
    let mut env = BTreeMap::new();
    if !cfg.proxy_token.trim().is_empty() {
        env.insert(
            "NACHO_ACP_TOKEN".to_owned(),
            cfg.proxy_token.trim().to_owned(),
        );
    }
    let _ = run_vm_cmd(
        host,
        cfg,
        sandbox_id,
        VmCmd {
            command: &launch,
            env,
            timeout_secs: 30,
            detached: true,
        },
    )
    .await?;
    verify_proxy_health(host, cfg, sandbox_id, port).await
}

async fn verify_proxy_health<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    sandbox_id: &str,
    port: u16,
) -> Result<bool, HostError> {
    let wait_cmd = format!(
        "for i in $(seq 1 32); do \
           H=$(curl -sf http://127.0.0.1:{port}/health 2>/dev/null || true); \
           API=$(printf '%s' \"$H\" | sed -n 's/.*\"proxy_api\":[[:space:]]*\\([0-9][0-9]*\\).*/\\1/p'); \
           if [ -n \"$API\" ] && [ \"$API\" -ge {MIN_PROXY_API} ]; then echo STARTED; exit 0; fi; \
           if [ -n \"$H\" ]; then echo OUTDATED; exit 2; fi; \
           sleep 0.25; \
         done; \
         tail -n 8 /tmp/nacho-acp-proxy.log 2>/dev/null >&2 || true; exit 1"
    );
    let res = run_vm_cmd(
        host,
        cfg,
        sandbox_id,
        VmCmd {
            command: &wait_cmd,
            env: BTreeMap::new(),
            timeout_secs: 30,
            detached: false,
        },
    )
    .await?;
    let exit_code = res.get("exitCode").and_then(Value::as_i64).unwrap_or(0);
    if exit_code == 0 {
        return Ok(true);
    }
    if exit_code == 2 {
        return Ok(false);
    }
    let detail = extract_cmd_error(&res);
    Err(HostError::new(
        "boat_acp_proxy_start",
        format!("Nacho agent runtime failed to start on Boat.dev: {detail}"),
    ))
}

struct VmCmd<'a> {
    command: &'a str,
    env: BTreeMap<String, String>,
    timeout_secs: u64,
    detached: bool,
}

async fn run_vm_cmd<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    sandbox_id: &str,
    spec: VmCmd<'_>,
) -> Result<Value, HostError> {
    let mut body = json!({
        "command": spec.command,
        "env": spec.env,
        "timeoutSeconds": spec.timeout_secs,
    });
    if spec.detached
        && let Some(obj) = body.as_object_mut()
    {
        obj.insert("detached".to_owned(), Value::Bool(true));
    }
    let path = format!("/sandboxes/{sandbox_id}/commands");
    let timeout_ms = spec.timeout_secs.saturating_add(30).saturating_mul(1_000);
    boat_json_with(
        host,
        cfg,
        BoatHttpReq {
            method: "POST",
            path: &path,
            body: Some(body),
            timeout_ms,
        },
    )
    .await
}

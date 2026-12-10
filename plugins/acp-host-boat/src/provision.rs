use std::collections::BTreeMap;

use serde_json::{Value, json};

use crate::api::{BoatAcpConfig, boat_json, report_status, shell_quote};
use crate::host::{Host, HostError};

const PROXY_REPO_URL: &str = "https://github.com/OlaHulleberg/nacho.git";
const PROXY_FALLBACK_BRANCH: &str = "feat/compute-agents-ui-auth";
const PROXY_RELEASE_BASE: &str =
    "https://github.com/OlaHulleberg/nacho/releases/latest/download/nacho-acp-proxy-linux";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProxyProbe {
    Ready,
    Outdated,
    Stopped,
    Missing,
}

pub(crate) async fn ensure_proxy_ready<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    sandbox_id: &str,
    idle_secs: u64,
) -> Result<(), HostError> {
    let state = probe_proxy(host, cfg, sandbox_id).await?;
    if state == ProxyProbe::Ready {
        return Ok(());
    }
    if state == ProxyProbe::Stopped {
        report_status(host, cfg, "Starting Nacho agent runtime on Boat.dev...").await;
        if start_and_verify(host, cfg, sandbox_id, idle_secs).await? {
            return Ok(());
        }
        install_or_update(host, cfg, sandbox_id, true).await?;
    } else {
        install_or_update(host, cfg, sandbox_id, state == ProxyProbe::Outdated).await?;
    }
    report_status(host, cfg, "Starting Nacho agent runtime on Boat.dev...").await;
    if start_and_verify(host, cfg, sandbox_id, idle_secs).await? {
        return Ok(());
    }
    Err(HostError::new(
        "boat_acp_proxy_start",
        "Nacho agent runtime installed on Boat.dev, but failed to start cleanly.",
    ))
}

async fn probe_proxy<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    sandbox_id: &str,
) -> Result<ProxyProbe, HostError> {
    let port = cfg.proxy_port;
    let bin = shell_quote(&cfg.start_command);
    let cmd = format!(
        "export PATH=\"$HOME/.local/bin:/usr/local/bin:$PATH\"; \
         H=$(curl -sf http://127.0.0.1:{port}/health 2>/dev/null || true); \
         case \"$H\" in *'\"auth_supported\":true'*) echo READY; exit 0 ;; esac; \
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
            env: BTreeMap::new(),
            timeout_secs: 30,
        },
    )
    .await?;
    let out = res.get("stdout").and_then(Value::as_str).unwrap_or_default();
    Ok(parse_probe(out))
}

pub(crate) fn parse_probe(stdout: &str) -> ProxyProbe {
    let trimmed = stdout.trim();
    if trimmed.contains("READY") || trimmed.is_empty() {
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
    updating: bool,
) -> Result<(), HostError> {
    let msg = if updating {
        "Updating Nacho agent runtime on Boat.dev..."
    } else {
        "Installing Nacho agent runtime on Boat.dev..."
    };
    report_status(host, cfg, msg).await;
    let cmd = build_install_script();
    let res = run_vm_cmd(
        host,
        cfg,
        sandbox_id,
        VmCmd {
            command: &cmd,
            env: BTreeMap::new(),
            timeout_secs: 480,
        },
    )
    .await?;
    let exit_code = res.get("exitCode").and_then(Value::as_i64).unwrap_or(0);
    if exit_code == 0 {
        return Ok(());
    }
    let stderr = res
        .get("stderr")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    let detail: String = if stderr.is_empty() {
        "installer exited with non-zero status".to_owned()
    } else {
        stderr
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or(stderr)
            .chars()
            .take(220)
            .collect()
    };
    Err(HostError::new(
        "boat_acp_install",
        format!("Could not install Nacho agent runtime on Boat.dev: {detail}"),
    ))
}

fn build_install_script() -> String {
    format!(
        "set -e; \
         export PATH=\"$HOME/.cargo/bin:$HOME/.local/bin:/usr/local/bin:$PATH\"; \
         pkill -f nacho-acp-proxy >/dev/null 2>&1 || true; \
         DEST=/usr/local/bin/nacho-acp-proxy; \
         if [ ! -w /usr/local/bin ]; then mkdir -p \"$HOME/.local/bin\"; DEST=\"$HOME/.local/bin/nacho-acp-proxy\"; fi; \
         ARCH=$(uname -m); \
         if curl -fsSL \"{PROXY_RELEASE_BASE}-$ARCH\" -o /tmp/nacho-acp-proxy.dl 2>/dev/null && [ -s /tmp/nacho-acp-proxy.dl ]; then \
           chmod +x /tmp/nacho-acp-proxy.dl && mv /tmp/nacho-acp-proxy.dl \"$DEST\" && exit 0; \
         fi; \
         rm -f /tmp/nacho-acp-proxy.dl; \
         if ! command -v cargo >/dev/null 2>&1; then \
           curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal >/dev/null 2>&1; \
           export PATH=\"$HOME/.cargo/bin:$PATH\"; \
         fi; \
         WORK=/tmp/nacho-proxy-build; rm -rf \"$WORK\"; \
         git clone --depth 1 \"{PROXY_REPO_URL}\" \"$WORK\" >/dev/null 2>&1; \
         if [ ! -f \"$WORK/plugins/acp-remote/proxy/src/auth.rs\" ]; then \
           git -C \"$WORK\" fetch --depth 1 origin \"{PROXY_FALLBACK_BRANCH}\" >/dev/null 2>&1 && \
           git -C \"$WORK\" checkout FETCH_HEAD >/dev/null 2>&1; \
         fi; \
         cargo build --release --manifest-path \"$WORK/plugins/acp-remote/proxy/Cargo.toml\" >/dev/null 2>&1; \
         cp \"$WORK/plugins/acp-remote/proxy/target/release/nacho-acp-proxy\" \"$DEST\" && chmod +x \"$DEST\"; \
         rm -rf \"$WORK\""
    )
}

async fn start_and_verify<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    sandbox_id: &str,
    idle_secs: u64,
) -> Result<bool, HostError> {
    let port = cfg.proxy_port;
    let bin = shell_quote(&cfg.start_command);
    let cmd = format!(
        "export PATH=\"$HOME/.local/bin:/usr/local/bin:$PATH\"; \
         pkill -f nacho-acp-proxy >/dev/null 2>&1 || true; \
         nohup {bin} --port {port} --idle-timeout {idle_secs} >/tmp/nacho-acp-proxy.log 2>&1 & \
         for i in $(seq 1 24); do \
           H=$(curl -sf http://127.0.0.1:{port}/health 2>/dev/null || true); \
           case \"$H\" in *'\"auth_supported\":true'*) echo STARTED; exit 0 ;; esac; \
           if [ -n \"$H\" ]; then echo OUTDATED; exit 2; fi; \
           sleep 0.25; \
         done; \
         tail -n 8 /tmp/nacho-acp-proxy.log 2>/dev/null >&2 || true; exit 1"
    );
    let mut env = BTreeMap::new();
    if !cfg.proxy_token.trim().is_empty() {
        env.insert(
            "NACHO_ACP_TOKEN".to_owned(),
            cfg.proxy_token.trim().to_owned(),
        );
    }
    let res = run_vm_cmd(
        host,
        cfg,
        sandbox_id,
        VmCmd {
            command: &cmd,
            env,
            timeout_secs: 60,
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
    let stderr = res
        .get("stderr")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    if stderr.is_empty() {
        Ok(false)
    } else {
        let snippet: String = stderr.chars().take(220).collect();
        Err(HostError::new(
            "boat_acp_proxy_start",
            format!("Nacho agent runtime failed to start on Boat.dev: {snippet}"),
        ))
    }
}

struct VmCmd<'a> {
    command: &'a str,
    env: BTreeMap<String, String>,
    timeout_secs: u64,
}

async fn run_vm_cmd<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    sandbox_id: &str,
    spec: VmCmd<'_>,
) -> Result<Value, HostError> {
    let body = json!({
        "command": spec.command,
        "env": spec.env,
        "timeoutSeconds": spec.timeout_secs,
    });
    let path = format!("/sandboxes/{sandbox_id}/commands");
    boat_json(host, cfg, "POST", &path, Some(body)).await
}

use std::collections::BTreeMap;

use serde_json::{Value, json};

use crate::api::{BoatAcpConfig, boat_json, report_status, shell_quote};
use crate::host::{Host, HostError};

const PROXY_REPO_TARBALL_MAIN: &str =
    "https://github.com/OlaHulleberg/nacho/archive/refs/heads/main.tar.gz";
const PROXY_REPO_TARBALL_FALLBACK: &str =
    "https://github.com/OlaHulleberg/nacho/archive/refs/heads/feat/compute-agents-ui-auth.tar.gz";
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
    if state == ProxyProbe::Missing {
        install_or_update(host, cfg, sandbox_id, true).await?;
        report_status(host, cfg, "Starting Nacho agent runtime on Boat.dev...").await;
        if start_and_verify(host, cfg, sandbox_id, idle_secs).await? {
            return Ok(());
        }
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
         case \"$H\" in *'\"proxy_api\":2'*) echo READY; exit 0 ;; esac; \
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
    force_source_update: bool,
) -> Result<(), HostError> {
    let msg = if force_source_update {
        "Updating Nacho agent runtime on Boat.dev..."
    } else {
        "Installing Nacho agent runtime on Boat.dev..."
    };
    report_status(host, cfg, msg).await;
    let cmd = build_install_script(!force_source_update);
    let res = run_vm_cmd(
        host,
        cfg,
        sandbox_id,
        VmCmd {
            command: &cmd,
            env: BTreeMap::new(),
            timeout_secs: 480,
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
        format!("Could not install Nacho agent runtime on Boat.dev: {detail}"),
    ))
}

fn extract_cmd_error(res: &Value) -> String {
    for field in ["stderr", "stdout"] {
        if let Some(text) = res.get(field).and_then(Value::as_str)
            && let Some(line) = text.lines().rev().find(|l| !l.trim().is_empty())
        {
            return line.trim().chars().take(220).collect();
        }
    }
    let code = res.get("exitCode").and_then(Value::as_i64).unwrap_or(1);
    format!("installer exited with code {code}")
}

pub(crate) fn build_install_script(try_release_binary: bool) -> String {
    let release_step = if try_release_binary {
        format!(
            "ARCH=$(uname -m); \
             if curl -fsSL \"{PROXY_RELEASE_BASE}-$ARCH\" -o /tmp/nacho-acp-proxy.dl 2>>\"$LOG\" && [ -s /tmp/nacho-acp-proxy.dl ]; then \
               chmod +x /tmp/nacho-acp-proxy.dl && mv /tmp/nacho-acp-proxy.dl \"$DEST\" && exit 0; \
             fi; \
             rm -f /tmp/nacho-acp-proxy.dl; "
        )
    } else {
        String::new()
    };
    format!(
        "LOG=/tmp/nacho-install.log; \
         exec 9>/tmp/nacho-install.lock; \
         if command -v flock >/dev/null 2>&1; then flock 9; fi; \
         : > \"$LOG\"; \
         fail() {{ tail -n 10 \"$LOG\" >&2; exit 1; }}; \
         export PATH=\"$HOME/.cargo/bin:$HOME/.local/bin:/usr/local/bin:$PATH\"; \
         DEST=/usr/local/bin/nacho-acp-proxy; \
         if [ ! -w /usr/local/bin ]; then mkdir -p \"$HOME/.local/bin\"; DEST=\"$HOME/.local/bin/nacho-acp-proxy\"; fi; \
         if [ -f /tmp/nacho-install.v2.ok ] && [ -x \"$DEST\" ]; then exit 0; fi; \
         pkill -x nacho-acp-proxy >/dev/null 2>&1 || true; \
         {release_step}\
         if ! command -v cc >/dev/null 2>&1 && command -v apt-get >/dev/null 2>&1; then \
           (apt-get update && apt-get install -y --no-install-recommends build-essential pkg-config) >>\"$LOG\" 2>&1 || true; \
         fi; \
         if ! command -v cargo >/dev/null 2>&1; then \
           curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal >>\"$LOG\" 2>&1 || fail; \
           export PATH=\"$HOME/.cargo/bin:$PATH\"; \
         fi; \
         WORK=/tmp/nacho-proxy-build; rm -rf \"$WORK\"; mkdir -p \"$WORK\"; \
         curl -fsSL \"{PROXY_REPO_TARBALL_MAIN}\" | tar -xz --strip-components=1 -C \"$WORK\" >>\"$LOG\" 2>&1 || fail; \
         if [ ! -f \"$WORK/plugins/acp-remote/proxy/src/models.rs\" ]; then \
           rm -rf \"$WORK\"; mkdir -p \"$WORK\"; \
           curl -fsSL \"{PROXY_REPO_TARBALL_FALLBACK}\" | tar -xz --strip-components=1 -C \"$WORK\" >>\"$LOG\" 2>&1 || fail; \
         fi; \
         cargo build --release --manifest-path \"$WORK/plugins/acp-remote/proxy/Cargo.toml\" >>\"$LOG\" 2>&1 || fail; \
         cp \"$WORK/plugins/acp-remote/proxy/target/release/nacho-acp-proxy\" \"$DEST\" && chmod +x \"$DEST\" && touch /tmp/nacho-install.v2.ok || fail; \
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
           case \"$H\" in *'\"proxy_api\":2'*) echo STARTED; exit 0 ;; esac; \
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
    boat_json(host, cfg, "POST", &path, Some(body)).await
}

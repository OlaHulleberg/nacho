use std::collections::BTreeMap;

use nacho_contracts::projects::{ShellRunReq, ShellRunRes};
use nacho_contracts::services;
use serde_json::{Value, json};

use crate::api::{BoatAcpConfig, BoatHttpReq, boat_json_with, report_status, shell_quote};
use crate::host::{Host, HostError, call_json};

const PROXY_REPO_ARCHIVE_BASE: &str = "https://github.com/OlaHulleberg/nacho/archive/refs/heads";
const PROXY_ROLLING_RELEASE_BASE: &str =
    "https://github.com/OlaHulleberg/nacho/releases/download/acp-proxy-latest/nacho-acp-proxy-linux";
const PROXY_LATEST_RELEASE_BASE: &str =
    "https://github.com/OlaHulleberg/nacho/releases/latest/download/nacho-acp-proxy-linux";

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
    pub use_cache_stamp: bool,
    pub binary_urls: Vec<String>,
    pub source_refs: Vec<String>,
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
        let outdated = state == ProxyProbe::Outdated;
        install_or_update(host, cfg, opts.sandbox_id, outdated, opts.session_id).await?;
    }
    if start_proxy_with_status(host, cfg, opts.sandbox_id, opts.idle_secs, opts.session_id).await?
    {
        return Ok(());
    }
    if state == ProxyProbe::Missing {
        install_or_update(host, cfg, opts.sandbox_id, true, opts.session_id).await?;
        if start_proxy_with_status(host, cfg, opts.sandbox_id, opts.idle_secs, opts.session_id)
            .await?
        {
            return Ok(());
        }
    }
    Err(HostError::new(
        "boat_acp_proxy_start",
        "Nacho agent runtime installed on Boat.dev, but failed to start cleanly.",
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
    force_source_update: bool,
    session_id: Option<&str>,
) -> Result<(), HostError> {
    let msg = if force_source_update {
        "Updating Nacho agent runtime on Boat.dev..."
    } else {
        "Installing Nacho agent runtime on Boat.dev..."
    };
    report_status(host, cfg, session_id, msg).await;
    let spec = resolve_install_spec(host, cfg, force_source_update).await;
    let cmd = build_install_script(&spec);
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

pub(crate) async fn resolve_install_spec<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    force_source_update: bool,
) -> ProxyInstallSpec {
    let channel = effective_channel(cfg);
    let custom_url = effective_binary_url(cfg);
    let allow_dev_branch = channel != "release";
    let mut binary_urls = Vec::new();
    if let Some(url) = custom_url {
        binary_urls.push(url);
    }
    if !force_source_update && channel != "dev" {
        binary_urls.push(format!("{PROXY_ROLLING_RELEASE_BASE}-{{arch}}"));
        binary_urls.push(format!("{PROXY_LATEST_RELEASE_BASE}-{{arch}}"));
    }
    let mut source_refs = Vec::new();
    if let Some(dev_ref) = effective_source_ref(host, cfg, allow_dev_branch).await
        && dev_ref != "main"
    {
        source_refs.push(dev_ref);
    }
    source_refs.push("main".to_owned());
    ProxyInstallSpec {
        use_cache_stamp: !force_source_update && channel != "dev",
        binary_urls,
        source_refs,
    }
}

fn effective_channel(cfg: &BoatAcpConfig) -> String {
    let raw = cfg
        .proxy_channel
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| native_env("NACHO_ACP_PROXY_CHANNEL"))
        .unwrap_or_else(|| "auto".to_owned());
    match raw.to_ascii_lowercase().as_str() {
        "release" => "release".to_owned(),
        "dev" => "dev".to_owned(),
        _ => "auto".to_owned(),
    }
}

fn effective_binary_url(cfg: &BoatAcpConfig) -> Option<String> {
    cfg.proxy_binary_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| native_env("NACHO_ACP_PROXY_URL"))
}

async fn effective_source_ref<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    dev_mode: bool,
) -> Option<String> {
    if let Some(explicit) = cfg
        .proxy_source_ref
        .as_deref()
        .map(str::trim)
        .filter(|s| is_safe_git_ref(s))
    {
        return Some(explicit.to_owned());
    }
    if let Some(env_ref) = native_env("NACHO_ACP_PROXY_BRANCH")
        .filter(|s| is_safe_git_ref(s))
    {
        return Some(env_ref);
    }
    if dev_mode {
        if let Some(branch) = detect_local_nacho_branch(host).await {
            return Some(branch);
        }
        return detect_native_checkout_branch();
    }
    None
}

#[cfg(feature = "native")]
pub(crate) fn detect_native_checkout_branch() -> Option<String> {
    let mut starts = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        starts.push(cwd);
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        starts.push(dir.to_path_buf());
    }
    for start in starts {
        if let Some(root) = find_nacho_repo_root(&start)
            && let Some(branch) = read_git_branch(&root)
            && is_safe_git_ref(&branch)
        {
            return Some(branch);
        }
    }
    None
}

#[cfg(not(feature = "native"))]
pub(crate) fn detect_native_checkout_branch() -> Option<String> {
    None
}

#[cfg(feature = "native")]
fn find_nacho_repo_root(start: &std::path::Path) -> Option<std::path::PathBuf> {
    for dir in start.ancestors() {
        if dir.join("plugins/acp-remote/proxy/Cargo.toml").is_file() {
            return Some(dir.to_path_buf());
        }
    }
    None
}

#[cfg(feature = "native")]
fn read_git_branch(repo_root: &std::path::Path) -> Option<String> {
    let dot_git = repo_root.join(".git");
    let head_path = if dot_git.is_dir() {
        dot_git.join("HEAD")
    } else if dot_git.is_file() {
        let content = std::fs::read_to_string(&dot_git).ok()?;
        let raw_dir = content.trim().strip_prefix("gitdir:")?.trim();
        let resolved = std::path::Path::new(raw_dir);
        if resolved.is_absolute() {
            resolved.join("HEAD")
        } else {
            repo_root.join(resolved).join("HEAD")
        }
    } else {
        return None;
    };
    let head = std::fs::read_to_string(head_path).ok()?;
    let branch = head.trim().strip_prefix("ref: refs/heads/")?.trim();
    (!branch.is_empty()).then(|| branch.to_owned())
}

async fn detect_local_nacho_branch<H: Host>(host: &H) -> Option<String> {
    let req = ShellRunReq {
        cwd: ".".to_owned(),
        command: "[ -f plugins/acp-remote/proxy/Cargo.toml ] && git rev-parse --abbrev-ref HEAD"
            .to_owned(),
        timeout_ms: Some(2_000),
        stdin: None,
        session_id: None,
    };
    let res: ShellRunRes = call_json(host, services::SHELL_LOCAL, "run", &req)
        .await
        .ok()?;
    if res.exit_code != 0 {
        return None;
    }
    let branch = res.stdout.trim();
    if branch.is_empty() || branch == "HEAD" || !is_safe_git_ref(branch) {
        return None;
    }
    Some(branch.to_owned())
}

fn is_safe_git_ref(value: &str) -> bool {
    !value.is_empty()
        && !value.contains("..")
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '-' | '_' | '.'))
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
                || lower.contains("killed")
                || lower.contains("denied")
                || lower.contains("not found")
        })
        .or_else(|| lines.last().copied())
}

pub(crate) fn build_install_script(spec: &ProxyInstallSpec) -> String {
    let stamp = format!("/tmp/nacho-install.v{MIN_PROXY_API}.ok");
    let cache_guard = if spec.use_cache_stamp {
        format!("if [ -f {stamp} ] && [ -x \"$DEST\" ]; then exit 0; fi; ")
    } else {
        String::new()
    };
    let binary_steps = build_binary_download_steps(&spec.binary_urls);
    let source_steps = build_source_fetch_steps(&spec.source_refs);
    format!(
        "LOG=/tmp/nacho-install.log; \
         exec 9>/tmp/nacho-install.lock; \
         if command -v flock >/dev/null 2>&1; then flock 9; fi; \
         : > \"$LOG\"; \
         fail() {{ tail -n 12 \"$LOG\" >&2; exit 1; }}; \
         export PATH=\"$HOME/.cargo/bin:$HOME/.local/bin:/usr/local/bin:$PATH\"; \
         DEST=/usr/local/bin/nacho-acp-proxy; \
         if [ ! -w /usr/local/bin ]; then mkdir -p \"$HOME/.local/bin\"; DEST=\"$HOME/.local/bin/nacho-acp-proxy\"; fi; \
         {cache_guard}\
         pkill -x nacho-acp-proxy >/dev/null 2>&1 || true; \
         ARCH=$(uname -m); \
         {binary_steps}\
         if ! command -v cc >/dev/null 2>&1 && command -v apt-get >/dev/null 2>&1; then \
           (apt-get update && apt-get install -y --no-install-recommends build-essential pkg-config) >>\"$LOG\" 2>&1 || true; \
         fi; \
         if ! command -v cargo >/dev/null 2>&1; then \
           curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal >>\"$LOG\" 2>&1 || fail; \
           export PATH=\"$HOME/.cargo/bin:$PATH\"; \
         fi; \
         WORK=/tmp/nacho-proxy-build; rm -rf \"$WORK\"; \
         {source_steps}\
         if [ ! -f \"$WORK/plugins/acp-remote/proxy/src/acp_auth.rs\" ]; then echo 'proxy source missing acp_auth.rs' >>\"$LOG\"; fail; fi; \
         CARGO_BUILD_JOBS=1 CARGO_PROFILE_DEV_DEBUG=0 CARGO_TARGET_DIR=/tmp/nacho-proxy-target \
           cargo build --manifest-path \"$WORK/plugins/acp-remote/proxy/Cargo.toml\" >>\"$LOG\" 2>&1 || fail; \
         cp /tmp/nacho-proxy-target/debug/nacho-acp-proxy \"$DEST\" && chmod +x \"$DEST\" && touch {stamp} || fail; \
         rm -rf \"$WORK\""
    )
}

fn build_binary_download_steps(urls: &[String]) -> String {
    let stamp = format!("/tmp/nacho-install.v{MIN_PROXY_API}.ok");
    let mut out = String::new();
    for raw in urls {
        let expanded = raw.replace("{arch}", "$ARCH");
        let safe = expanded.replace('"', "");
        out.push_str(&format!(
            "if curl -fsSL \"{safe}\" -o /tmp/nacho-acp-proxy.dl 2>/dev/null && [ -s /tmp/nacho-acp-proxy.dl ]; then \
               chmod +x /tmp/nacho-acp-proxy.dl && mv /tmp/nacho-acp-proxy.dl \"$DEST\" && touch {stamp} && exit 0; \
             fi; \
             rm -f /tmp/nacho-acp-proxy.dl; "
        ));
    }
    out
}

fn build_source_fetch_steps(refs: &[String]) -> String {
    let mut out = String::new();
    for git_ref in refs {
        let url = format!("{PROXY_REPO_ARCHIVE_BASE}/{git_ref}.tar.gz");
        out.push_str(&format!(
            "if [ ! -f \"$WORK/plugins/acp-remote/proxy/src/acp_auth.rs\" ]; then \
               rm -rf \"$WORK\"; mkdir -p \"$WORK\"; \
               curl -fsSL \"{url}\" | tar -xz --strip-components=1 -C \"$WORK\" >>\"$LOG\" 2>&1 || true; \
             fi; "
        ));
    }
    out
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

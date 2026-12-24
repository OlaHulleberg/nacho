use std::net::TcpListener;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use nacho_contracts::acp_remote::{
    AcpAuthAttempt, AcpAuthState, AcpAuthStatus, AcpHarnessIntegrations, AcpHarnessProfile,
    AcpIntegrationApiSpec, AcpIntegrationInfo, AcpIntegrationMethod, AcpIntegrationMethodKind,
    AcpProxyInstallReq, AcpProxyIntegrationDisconnectReq, AcpProxyIntegrationKeyReq,
    AcpProxyIntegrationOAuthReq,
};
use reqwest::Method;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};
use tokio::sync::Mutex;

use crate::auth::{
    AuthAttemptRecord, apply_saved_env, binary_exists_with,
    extended_path_with, parse_loopback_callback_url, replay_loopback_callback, resolve_binary_with,
};
use crate::auth_parse::strip_ansi;
use crate::integrations_parse::{
    classify_oauth_challenge, extract_api_error, extract_oauth_code, is_safe_segment,
    merge_form_answers, parse_integrations_json, render_path, summarize_connections,
};
use crate::readiness::{ensure_cli_installed_with, ready_command};
use crate::state::{ProxyState, random_hex_secret};

const DAEMON_BOOT_TIMEOUT_MS: u64 = 20_000;
const DAEMON_PROBE_TIMEOUT_MS: u64 = 1_500;
const DAEMON_READY_POLL_MS: u64 = 50;
const DAEMON_REQUEST_TIMEOUT_SECS: u64 = 20;
const CATALOG_POPULATE_WAIT_MS: u64 = 5_000;
const DEFAULT_OAUTH_TIMEOUT_SECS: u64 = 600;
const MAX_STDERR_BYTES: usize = 8_192;

pub(crate) struct WarmIntegrationDaemon {
    pub port: u16,
    pub password: String,
    pub basic_user: Option<String>,
    pub child: Child,
    pub last_used: Instant,
}

impl WarmIntegrationDaemon {
    pub(crate) fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }
}

#[derive(Clone)]
struct DaemonEndpoint {
    port: u16,
    password: String,
    basic_user: Option<String>,
    freshly_spawned: bool,
}

struct DaemonCall<'a> {
    method: Method,
    path: &'a str,
    body: Option<Value>,
    timeout: Duration,
}

impl<'a> DaemonCall<'a> {
    fn new(method: Method, path: &'a str, body: Option<Value>) -> Self {
        Self {
            method,
            path,
            body,
            timeout: Duration::from_secs(DAEMON_REQUEST_TIMEOUT_SECS),
        }
    }

    fn probe(path: &'a str, timeout: Duration) -> Self {
        Self {
            method: Method::GET,
            path,
            body: None,
            timeout,
        }
    }
}

#[derive(Clone)]
pub(crate) struct RemoteOAuthAttempt {
    pub harness: AcpHarnessProfile,
    pub integration_id: String,
    pub integration_name: String,
    pub remote_attempt_id: String,
    pub accepts_pasted_callback: bool,
}

pub(crate) async fn install_harness(
    state: &ProxyState,
    req: &AcpProxyInstallReq,
) -> Result<AcpHarnessIntegrations, crate::version::UpdateError> {
    let harness = &req.harness;
    let auth = harness.auth.as_ref();
    let api = auth.and_then(|spec| spec.integration_api.as_ref());
    let command = auth.and_then(|spec| spec.install_command.as_deref());
    if api.is_some() && let Some(command) = command.filter(|s| !s.trim().is_empty()) {
        crate::version::run_install_or_update(state, harness, command).await?;
    } else {
        let _guard = ensure_cli_installed_with(state, harness).await?;
    }
    if !binary_exists_with(&harness.command, &harness.launch.extra_path_dirs) {
        return Err(format!(
            "`{}` was not found after running installer",
            harness.command
        )
        .into());
    }
    if api.is_some() {
        return Ok(list_integrations(state, harness).await?);
    }
    Ok(AcpHarnessIntegrations {
        harness_id: harness.id.clone(),
        host_id: String::new(),
        installed: true,
        integrations: Vec::new(),
        detail: Some(format!("{} installed", harness.label)),
        checked_at_ms: Some(now_ms()),
    })
}

pub(crate) async fn list_integrations(
    state: &ProxyState,
    harness: &AcpHarnessProfile,
) -> Result<AcpHarnessIntegrations, String> {
    let api = require_api(harness)?;
    let guard = ready_command(state, harness).await;
    if guard.is_err() || !binary_exists_with(&harness.command, &harness.launch.extra_path_dirs) {
        return Ok(AcpHarnessIntegrations {
            harness_id: harness.id.clone(),
            host_id: String::new(),
            installed: false,
            integrations: Vec::new(),
            detail: Some(guard.err().unwrap_or_else(|| "Not installed".to_owned())),
            checked_at_ms: Some(now_ms()),
        });
    }
    list_ready_integrations(state, harness, api).await
}

async fn list_ready_integrations(
    state: &ProxyState,
    harness: &AcpHarnessProfile,
    api: &AcpIntegrationApiSpec,
) -> Result<AcpHarnessIntegrations, String> {
    let integrations = fetch_integrations_populated(state, harness, api).await?;
    let detail = integrations_detail(&integrations);
    Ok(AcpHarnessIntegrations {
        harness_id: harness.id.clone(),
        host_id: String::new(),
        installed: true,
        integrations,
        detail: Some(detail),
        checked_at_ms: Some(now_ms()),
    })
}

pub(crate) async fn check_integration_status(
    state: &ProxyState,
    harness: &AcpHarnessProfile,
) -> AcpAuthStatus {
    let checked_at_ms = Some(now_ms());
    match list_integrations(state, harness).await {
        Ok(res) if !res.installed => AcpAuthStatus {
            harness_id: harness.id.clone(),
            host_id: String::new(),
            state: AcpAuthState::SignedOut,
            identity: None,
            detail: res.detail,
            checked_at_ms,
        },
        Ok(res) => {
            let summary = summarize_connections(&res.integrations);
            let signed_in = summary.is_some();
            AcpAuthStatus {
                harness_id: harness.id.clone(),
                host_id: String::new(),
                state: if signed_in {
                    AcpAuthState::SignedIn
                } else {
                    AcpAuthState::SignedOut
                },
                identity: summary,
                detail: res.detail,
                checked_at_ms,
            }
        }
        Err(err) => AcpAuthStatus {
            harness_id: harness.id.clone(),
            host_id: String::new(),
            state: AcpAuthState::Error,
            identity: None,
            detail: Some(err),
            checked_at_ms,
        },
    }
}

pub(crate) async fn connect_key(
    state: &ProxyState,
    req: &AcpProxyIntegrationKeyReq,
) -> Result<AcpHarnessIntegrations, String> {
    let api = require_api(&req.harness)?;
    if !is_safe_segment(&req.integration_id) {
        return Err("Invalid integration identifier".to_owned());
    }
    let secret = req.key.trim();
    if secret.is_empty() {
        return Err("API key must not be empty".to_owned());
    }
    let _guard = ready_command(state, &req.harness).await?;
    let current = fetch_integrations_populated(state, &req.harness, api).await?;
    let method = find_key_method(&current, &req.integration_id);
    let mut answers = merge_form_answers(method, &req.answers);
    let label = answers.remove("label");
    let mut payload = json!({ "key": secret, "answer": answers });
    if let Some(label) = label {
        payload["label"] = label;
    }
    let path = render_path(&api.connect_key_path, &[("integration_id", &req.integration_id)]);
    let call = DaemonCall::new(Method::POST, &path, Some(payload));
    let (status, body) = call_daemon_with_repair(state, &req.harness, api, &call).await?;
    if status >= 400 {
        return Err(extract_api_error(&body, status));
    }
    state.evict_warm_for_harness(&req.harness.id).await;
    list_ready_integrations(state, &req.harness, api).await
}

pub(crate) async fn start_oauth(
    state: &ProxyState,
    req: &AcpProxyIntegrationOAuthReq,
) -> Result<AcpAuthAttempt, String> {
    let api = require_api(&req.harness)?;
    if !is_safe_segment(&req.integration_id) || !is_safe_segment(&req.method_id) {
        return Err("Invalid integration or method identifier".to_owned());
    }
    let command_guard = ready_command(state, &req.harness).await?;
    let current = fetch_integrations_populated(state, &req.harness, api).await?;
    let (integration_name, method) = find_oauth_method(&current, &req.integration_id, &req.method_id);
    let answers = merge_form_answers(method, &req.answers);
    let payload = json!({
        "methodID": req.method_id,
        "answer": answers,
    });
    let path = render_path(&api.connect_oauth_path, &[("integration_id", &req.integration_id)]);
    let call = DaemonCall::new(Method::POST, &path, Some(payload));
    let (status, body) = call_daemon_with_repair(state, &req.harness, api, &call).await?;
    if status >= 400 {
        return Err(extract_api_error(&body, status));
    }
    build_oauth_attempt(state, req, integration_name, &body, command_guard).await
}

async fn build_oauth_attempt(
    state: &ProxyState,
    req: &AcpProxyIntegrationOAuthReq,
    integration_name: String,
    body: &str,
    command_guard: tokio::sync::OwnedRwLockReadGuard<()>,
) -> Result<AcpAuthAttempt, String> {
    let parsed: Value =
        serde_json::from_str(body).map_err(|err| format!("Invalid OAuth response: {err}"))?;
    let data = parsed.get("data").unwrap_or(&parsed);
    let remote_attempt_id = data
        .get("attemptID")
        .or_else(|| data.get("attempt_id"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| "OAuth response missing attemptID".to_owned())?
        .to_owned();
    let attempt_id = format!("auth_{}", random_hex_secret()?);
    let snapshot = build_oauth_snapshot(&attempt_id, &req.harness.id, &integration_name, data);
    let timeout_secs = req
        .timeout_secs
        .unwrap_or(DEFAULT_OAUTH_TIMEOUT_SECS)
        .clamp(30, 900);
    let record = Arc::new(Mutex::new(AuthAttemptRecord {
        command_guard: Some(Arc::new(command_guard)),
        code_login: None,
        snapshot: snapshot.clone(),
        output: String::new(),
        stdin: None,
        child: None,
        cancel_tx: None,
        remote_oauth: Some(RemoteOAuthAttempt {
            harness: req.harness.clone(),
            integration_id: req.integration_id.clone(),
            integration_name,
            remote_attempt_id,
            accepts_pasted_callback: data.get("paste").and_then(Value::as_bool).unwrap_or(false),
        }),
        expires_at: Instant::now() + Duration::from_secs(timeout_secs),
    }));
    state.insert_auth_attempt(attempt_id, record).await;
    Ok(snapshot)
}

fn build_oauth_snapshot(
    attempt_id: &str,
    harness_id: &str,
    integration_name: &str,
    data: &Value,
) -> AcpAuthAttempt {
    let url = data.get("url").and_then(Value::as_str).map(str::to_owned);
    let instructions = data
        .get("instructions")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let mode = data.get("mode").and_then(Value::as_str);
    let user_code = extract_oauth_code(instructions.as_deref(), url.as_deref());
    let challenge_kind = classify_oauth_challenge(mode, user_code.as_deref());
    let detail = instructions.or_else(|| {
        Some(format!(
            "Open the link in your browser to connect {integration_name}."
        ))
    });
    AcpAuthAttempt {
        attempt_id: attempt_id.to_owned(),
        harness_id: harness_id.to_owned(),
        host_id: String::new(),
        challenge_kind,
        state: AcpAuthState::Pending,
        verification_url: url,
        user_code,
        identity: Some(integration_name.to_owned()),
        detail,
    }
}

pub(crate) async fn poll_remote_oauth(
    state: &ProxyState,
    remote: &RemoteOAuthAttempt,
    snapshot: &mut AcpAuthAttempt,
) -> Result<(), String> {
    let api = require_api(&remote.harness)?;
    let path = render_path(
        &api.poll_oauth_path,
        &[
            ("integration_id", &remote.integration_id),
            ("attempt_id", &remote.remote_attempt_id),
        ],
    );
    let call = DaemonCall::new(Method::GET, &path, None);
    let (status, body) = call_daemon_with_repair(state, &remote.harness, api, &call).await?;
    if status >= 400 {
        return Err(extract_api_error(&body, status));
    }
    apply_oauth_poll_body(remote, &body, snapshot);
    Ok(())
}

fn apply_oauth_poll_body(remote: &RemoteOAuthAttempt, body: &str, snapshot: &mut AcpAuthAttempt) {
    let Ok(parsed) = serde_json::from_str::<Value>(body) else {
        return;
    };
    let data = parsed.get("data").unwrap_or(&parsed);
    let state_str = data
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("pending");
    match state_str {
        "complete" | "completed" => {
            snapshot.state = AcpAuthState::SignedIn;
            snapshot.identity = Some(remote.integration_name.clone());
            snapshot.detail = Some(format!("Connected {}", remote.integration_name));
        }
        "failed" | "expired" | "cancelled" | "error" => {
            snapshot.state = AcpAuthState::Error;
            let err = data
                .get("error")
                .or_else(|| data.get("message"))
                .and_then(Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| format!("Authorization {state_str}"));
            snapshot.detail = Some(err);
        }
        _ => {}
    }
}

pub(crate) async fn complete_remote_oauth(
    state: &ProxyState,
    remote: &RemoteOAuthAttempt,
    code: &str,
    snapshot: &mut AcpAuthAttempt,
) -> Result<(), String> {
    if !remote.accepts_pasted_callback
        && let Some(local_url) = parse_loopback_callback_url(code)
    {
        replay_loopback_callback(&local_url).await?;
        for _ in 0..10 {
            poll_remote_oauth(state, remote, snapshot).await?;
            if snapshot.state != AcpAuthState::Pending {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        return Ok(());
    }
    let api = require_api(&remote.harness)?;
    let path = render_path(
        &api.complete_oauth_path,
        &[
            ("integration_id", &remote.integration_id),
            ("attempt_id", &remote.remote_attempt_id),
        ],
    );
    let call = DaemonCall::new(Method::POST, &path, Some(json!({ "code": code })));
    let (status, body) = call_daemon_with_repair(state, &remote.harness, api, &call).await?;
    if status >= 400 {
        return Err(extract_api_error(&body, status));
    }
    snapshot.state = AcpAuthState::SignedIn;
    snapshot.identity = Some(remote.integration_name.clone());
    snapshot.detail = Some(format!("Connected {}", remote.integration_name));
    Ok(())
}

pub(crate) async fn cancel_remote_oauth(state: &ProxyState, remote: &RemoteOAuthAttempt) {
    let Ok(api) = require_api(&remote.harness) else {
        return;
    };
    let path = render_path(
        &api.poll_oauth_path,
        &[
            ("integration_id", &remote.integration_id),
            ("attempt_id", &remote.remote_attempt_id),
        ],
    );
    let call = DaemonCall::new(Method::DELETE, &path, None);
    let _ = call_daemon_with_repair(state, &remote.harness, api, &call).await;
}

pub(crate) async fn disconnect_credential(
    state: &ProxyState,
    req: &AcpProxyIntegrationDisconnectReq,
) -> Result<AcpHarnessIntegrations, String> {
    let api = require_api(&req.harness)?;
    if !is_safe_segment(&req.credential_id) {
        return Err("Invalid credential identifier".to_owned());
    }
    let _guard = ready_command(state, &req.harness).await?;
    let path = render_path(
        &api.delete_credential_path,
        &[("credential_id", &req.credential_id)],
    );
    let call = DaemonCall::new(Method::DELETE, &path, None);
    let (status, body) = call_daemon_with_repair(state, &req.harness, api, &call).await?;
    if status >= 400 {
        return Err(extract_api_error(&body, status));
    }
    state.evict_warm_for_harness(&req.harness.id).await;
    list_ready_integrations(state, &req.harness, api).await
}

pub(crate) async fn get_json_path(
    state: &ProxyState,
    harness: &AcpHarnessProfile,
    path: &str,
) -> Result<(u16, String), String> {
    let api = require_api(harness)?;
    let call = DaemonCall::new(Method::GET, path, None);
    call_daemon_with_repair(state, harness, api, &call).await
}

fn require_api(harness: &AcpHarnessProfile) -> Result<&AcpIntegrationApiSpec, String> {
    harness
        .auth
        .as_ref()
        .and_then(|a| a.integration_api.as_ref())
        .ok_or_else(|| format!("Harness `{}` does not declare an integration API", harness.id))
}

async fn call_daemon_with_repair(
    state: &ProxyState,
    harness: &AcpHarnessProfile,
    api: &AcpIntegrationApiSpec,
    call: &DaemonCall<'_>,
) -> Result<(u16, String), String> {
    let endpoint = ensure_daemon(state, harness, api).await?;
    match daemon_request(state, &endpoint, call).await {
        Ok(res) => Ok(res),
        Err(err) if !endpoint.freshly_spawned => {
            evict_daemon(state, &harness.id).await;
            let fresh = ensure_daemon(state, harness, api).await?;
            daemon_request(state, &fresh, call).await.map_err(|_| err)
        }
        Err(err) => Err(err),
    }
}

async fn evict_daemon(state: &ProxyState, harness_id: &str) {
    let removed = state.integration_daemons.lock().await.remove(harness_id);
    if let Some(mut daemon) = removed {
        let _ = daemon.child.kill().await;
    }
}

async fn lookup_warm_daemon(state: &ProxyState, harness_id: &str) -> Option<DaemonEndpoint> {
    let mut map = state.integration_daemons.lock().await;
    if let Some(existing) = map.get_mut(harness_id) {
        if existing.is_alive() {
            existing.last_used = Instant::now();
            return Some(DaemonEndpoint {
                port: existing.port,
                password: existing.password.clone(),
                basic_user: existing.basic_user.clone(),
                freshly_spawned: false,
            });
        }
        map.remove(harness_id);
    }
    None
}

async fn ensure_daemon(
    state: &ProxyState,
    harness: &AcpHarnessProfile,
    api: &AcpIntegrationApiSpec,
) -> Result<DaemonEndpoint, String> {
    if let Some(existing) = lookup_warm_daemon(state, &harness.id).await {
        return Ok(existing);
    }
    let _permit = state
        .cold_spawn_sem
        .acquire()
        .await
        .map_err(|_| "cold spawn semaphore closed".to_owned())?;
    if let Some(existing) = lookup_warm_daemon(state, &harness.id).await {
        return Ok(existing);
    }
    let spawned = spawn_daemon(state, harness, api).await?;
    let endpoint = DaemonEndpoint {
        port: spawned.port,
        password: spawned.password.clone(),
        basic_user: spawned.basic_user.clone(),
        freshly_spawned: true,
    };
    state
        .integration_daemons
        .lock()
        .await
        .insert(harness.id.clone(), spawned);
    Ok(endpoint)
}

async fn spawn_daemon(
    state: &ProxyState,
    harness: &AcpHarnessProfile,
    api: &AcpIntegrationApiSpec,
) -> Result<WarmIntegrationDaemon, String> {
    let port = bind_ephemeral_port()?;
    let password = random_hex_secret()?;
    let mut child = build_daemon_command(harness, api, port, &password)
        .spawn()
        .map_err(|err| format!("Failed spawning `{}` integration daemon: {err}", harness.command))?;
    let stderr_tail = Arc::new(Mutex::new(String::new()));
    if let Some(stderr) = child.stderr.take() {
        spawn_stderr_drain(stderr, Arc::clone(&stderr_tail));
    }
    let probe_ep = DaemonEndpoint {
        port,
        password: password.clone(),
        basic_user: api.basic_user.clone(),
        freshly_spawned: true,
    };
    if let Err(err) =
        wait_for_daemon_ready(state, &mut child, &probe_ep, &api.list_path, &stderr_tail).await
    {
        let _ = child.kill().await;
        return Err(err);
    }
    Ok(WarmIntegrationDaemon {
        port,
        password,
        basic_user: api.basic_user.clone(),
        child,
        last_used: Instant::now(),
    })
}

fn bind_ephemeral_port() -> Result<u16, String> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .map_err(|err| format!("Failed binding ephemeral port for integration daemon: {err}"))?;
    let port = listener
        .local_addr()
        .map_err(|err| format!("Failed reading bound port: {err}"))?
        .port();
    drop(listener);
    Ok(port)
}

fn build_daemon_command(
    harness: &AcpHarnessProfile,
    api: &AcpIntegrationApiSpec,
    port: u16,
    password: &str,
) -> Command {
    let port_str = port.to_string();
    let args: Vec<String> = api
        .serve_args
        .iter()
        .map(|arg| arg.replace("{port}", &port_str))
        .collect();
    let extra = &harness.launch.extra_path_dirs;
    let resolved = resolve_binary_with(&harness.command, extra);
    let mut cmd = Command::new(&resolved);
    cmd.args(&args)
        .env("PATH", extended_path_with(extra))
        .env("NO_COLOR", "1")
        .env("BROWSER", "none")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(pw_env) = api.password_env.as_deref() {
        cmd.env(pw_env, password);
    }
    apply_saved_env(&mut cmd, &harness.id);
    cmd
}

fn spawn_stderr_drain<R: AsyncRead + Unpin + Send + 'static>(
    mut reader: R,
    buffer: Arc<Mutex<String>>,
) {
    tokio::spawn(async move {
        let mut chunk = [0_u8; 1024];
        while let Ok(n) = reader.read(&mut chunk).await {
            if n == 0 {
                break;
            }
            let text = String::from_utf8_lossy(&chunk[..n]);
            let mut guard = buffer.lock().await;
            guard.push_str(&text);
            if guard.len() > MAX_STDERR_BYTES {
                let mut start = guard.len() - MAX_STDERR_BYTES;
                while !guard.is_char_boundary(start) {
                    start += 1;
                }
                guard.drain(..start);
            }
        }
    });
}

async fn format_stderr_hint(stderr_tail: &Arc<Mutex<String>>) -> Option<String> {
    let raw = stderr_tail.lock().await.clone();
    let clean = strip_ansi(&raw);
    let line = clean
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())?;
    Some(line.chars().take(200).collect())
}

async fn wait_for_daemon_ready(
    state: &ProxyState,
    child: &mut Child,
    endpoint: &DaemonEndpoint,
    list_path: &str,
    stderr_tail: &Arc<Mutex<String>>,
) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_millis(DAEMON_BOOT_TIMEOUT_MS);
    let mut last_status: Option<u16> = None;
    while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
        if let Some(err) = check_child_exited(child, stderr_tail).await {
            return Err(err);
        }
        let probe_timeout = Duration::from_millis(DAEMON_PROBE_TIMEOUT_MS).min(remaining);
        let call = DaemonCall::probe(list_path, probe_timeout);
        if let Ok((code, _)) = daemon_request(state, endpoint, &call).await {
            if (200..300).contains(&code) {
                return Ok(());
            }
            last_status = Some(code);
        }
        if let Some(err) = check_child_exited(child, stderr_tail).await {
            return Err(err);
        }
        tokio::time::sleep(Duration::from_millis(DAEMON_READY_POLL_MS)).await;
    }
    let hint = format_stderr_hint(stderr_tail).await;
    Err(build_boot_timeout_error(last_status, hint.as_deref()))
}

async fn check_child_exited(
    child: &mut Child,
    stderr_tail: &Arc<Mutex<String>>,
) -> Option<String> {
    let status = child.try_wait().ok()??;
    tokio::time::sleep(Duration::from_millis(25)).await;
    let hint = format_stderr_hint(stderr_tail).await;
    match hint {
        Some(detail) => Some(format!("Integration daemon exited early ({status}): {detail}")),
        None => Some(format!("Integration daemon exited early ({status})")),
    }
}

fn build_boot_timeout_error(last_status: Option<u16>, stderr_hint: Option<&str>) -> String {
    match (last_status, stderr_hint) {
        (Some(code), Some(detail)) => {
            format!("Timed out waiting for integration daemon to start (HTTP {code}): {detail}")
        }
        (Some(code), None) => {
            format!("Timed out waiting for integration daemon to start (last status HTTP {code})")
        }
        (None, Some(detail)) => {
            format!("Timed out waiting for integration daemon to start: {detail}")
        }
        (None, None) => "Timed out waiting for integration daemon to start".to_owned(),
    }
}

async fn fetch_integrations_populated(
    state: &ProxyState,
    harness: &AcpHarnessProfile,
    api: &AcpIntegrationApiSpec,
) -> Result<Vec<AcpIntegrationInfo>, String> {
    let mut endpoint = ensure_daemon(state, harness, api).await?;
    let wait_ms = if endpoint.freshly_spawned {
        CATALOG_POPULATE_WAIT_MS
    } else {
        1_000
    };
    let deadline = Instant::now() + Duration::from_millis(wait_ms);
    let call = DaemonCall::new(Method::GET, &api.list_path, None);
    let mut previous = Vec::new();
    loop {
        let (status, body) = match daemon_request(state, &endpoint, &call).await {
            Ok(res) => res,
            Err(_) if !endpoint.freshly_spawned => {
                evict_daemon(state, &harness.id).await;
                endpoint = ensure_daemon(state, harness, api).await?;
                daemon_request(state, &endpoint, &call).await?
            }
            Err(err) => return Err(err),
        };
        if status >= 400 {
            return Err(extract_api_error(&body, status));
        }
        let parsed = parse_integrations_json(&body, &harness.id)?;
        if !endpoint.freshly_spawned && !parsed.is_empty() {
            return Ok(parsed);
        }
        let settled = !endpoint.freshly_spawned || parsed == previous;
        if (!parsed.is_empty() && settled) || Instant::now() >= deadline {
            return Ok(parsed);
        }
        previous = parsed;
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

async fn daemon_request(
    state: &ProxyState,
    endpoint: &DaemonEndpoint,
    call: &DaemonCall<'_>,
) -> Result<(u16, String), String> {
    let scheme = "http";
    let url = format!("{scheme}://127.0.0.1:{}{}", endpoint.port, call.path);
    let mut builder = state
        .http_client
        .request(call.method.clone(), &url)
        .timeout(call.timeout);
    if let Some(user) = endpoint.basic_user.as_deref() {
        builder = builder.basic_auth(user, Some(&endpoint.password));
    }
    if let Some(payload) = &call.body {
        builder = builder
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(payload.to_string());
    }
    let resp = builder
        .send()
        .await
        .map_err(|err| format!("Integration API request failed: {err}"))?;
    let status = resp.status().as_u16();
    let text = resp.text().await.unwrap_or_default();
    Ok((status, text))
}

fn find_key_method<'a>(
    list: &'a [AcpIntegrationInfo],
    integration_id: &str,
) -> Option<&'a AcpIntegrationMethod> {
    list.iter().find(|i| i.id == integration_id).and_then(|i| {
        i.methods
            .iter()
            .find(|m| m.kind == AcpIntegrationMethodKind::Key)
    })
}

fn find_oauth_method<'a>(
    list: &'a [AcpIntegrationInfo],
    integration_id: &str,
    method_id: &str,
) -> (String, Option<&'a AcpIntegrationMethod>) {
    match list.iter().find(|i| i.id == integration_id) {
        Some(item) => {
            let method = item.methods.iter().find(|m| m.id == method_id);
            (item.name.clone(), method)
        }
        None => (integration_id.to_owned(), None),
    }
}

fn integrations_detail(list: &[AcpIntegrationInfo]) -> String {
    let connected = list.iter().filter(|i| !i.connections.is_empty()).count();
    match connected {
        0 => format!("Installed · {} providers available", list.len()),
        1 => "1 provider connected".to_owned(),
        n => format!("{n} providers connected"),
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

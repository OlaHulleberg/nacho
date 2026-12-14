use std::cmp::Reverse;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use nacho_contracts::acp_remote::{
    AcpAuthAttempt, AcpAuthChallengeKind, AcpAuthState, AcpAuthStatus, AcpHarnessAuthSpec,
    AcpHarnessProfile, AcpProxyAuthKeyReq, AcpProxyAuthStartReq, AcpProxyAuthStatusReq,
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Mutex, oneshot};

use crate::acp_auth;
use crate::integrations::{self, RemoteOAuthAttempt};

use crate::auth_parse::{
    contains_http_scheme, extract_device_code, extract_identity, extract_url, is_safe_env_name,
    is_safe_id, parse_cli_auth_status, shell_quote, strip_ansi,
};
use crate::state::{ProxyState, command_in_path, random_hex_secret};

#[cfg(all(test, unix))]
mod path_tests;

const DEFAULT_AUTH_TIMEOUT_SECS: u64 = 600;
const INITIAL_WAIT_MS: u64 = 2500;
const RESPOND_WAIT_MS: u64 = 3000;
const LOOPBACK_WAIT_MS: u64 = 15_000;
const STATUS_TIMEOUT_SECS: u64 = 10;
const INSTALL_TIMEOUT_SECS: u64 = 180;

pub(crate) struct AuthAttemptRecord {
    pub command_guard: Option<Arc<tokio::sync::OwnedRwLockReadGuard<()>>>,
    pub snapshot: AcpAuthAttempt,
    pub output: String,
    pub stdin: Option<ChildStdin>,
    pub child: Option<Child>,
    pub cancel_tx: Option<oneshot::Sender<()>>,
    pub remote_oauth: Option<RemoteOAuthAttempt>,
    pub expires_at: Instant,
}

pub(crate) async fn check_status(
    state: &ProxyState,
    req: &AcpProxyAuthStatusReq,
) -> AcpAuthStatus {
    let harness = &req.harness;
    let checked_at_ms = Some(now_ms());
    let Some(spec) = harness.auth.as_ref() else {
        return AcpAuthStatus {
            harness_id: harness.id.clone(),
            host_id: String::new(),
            state: AcpAuthState::Unknown,
            identity: None,
            detail: Some("Managed directly on host".to_owned()),
            checked_at_ms,
        };
    };
    if spec.integration_api.is_some() {
        return integrations::check_integration_status(state, harness).await;
    }
    if let Some(env_var) = spec.api_key_env.as_deref()
        && has_configured_env_secret(&harness.id, env_var)
    {
        return AcpAuthStatus {
            harness_id: harness.id.clone(),
            host_id: String::new(),
            state: AcpAuthState::SignedIn,
            identity: None,
            detail: Some("API key configured".to_owned()),
            checked_at_ms,
        };
    }
    if let Some(method_id) = spec.acp_auth_method.as_deref() {
        return acp_auth::check_status(harness, method_id, checked_at_ms).await;
    }
    if spec.status_args.is_empty() {
        return AcpAuthStatus {
            harness_id: harness.id.clone(),
            host_id: String::new(),
            state: AcpAuthState::SignedOut,
            identity: None,
            detail: Some("Not signed in".to_owned()),
            checked_at_ms,
        };
    }
    probe_cli_status(harness, spec, checked_at_ms).await
}

async fn probe_cli_status(
    harness: &AcpHarnessProfile,
    spec: &AcpHarnessAuthSpec,
    checked_at_ms: Option<u64>,
) -> AcpAuthStatus {
    let extra = &harness.launch.extra_path_dirs;
    let mut cmd = Command::new(resolve_binary_with(&harness.command, extra));
    cmd.args(&spec.status_args)
        .env("PATH", extended_path_with(extra))
        .env("NO_COLOR", "1")
        .env("BROWSER", "none")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    apply_saved_env(&mut cmd, &harness.id);
    let output = tokio::time::timeout(Duration::from_secs(STATUS_TIMEOUT_SECS), cmd.output()).await;
    match output {
        Ok(Ok(out)) => interpret_status_output(&harness.id, out, checked_at_ms),
        Ok(Err(err)) => AcpAuthStatus {
            harness_id: harness.id.clone(),
            host_id: String::new(),
            state: AcpAuthState::Error,
            identity: None,
            detail: Some(format!("Status check failed: {err}")),
            checked_at_ms,
        },
        Err(_) => AcpAuthStatus {
            harness_id: harness.id.clone(),
            host_id: String::new(),
            state: AcpAuthState::Error,
            identity: None,
            detail: Some("Status check timed out".to_owned()),
            checked_at_ms,
        },
    }
}

fn interpret_status_output(
    harness_id: &str,
    out: std::process::Output,
    checked_at_ms: Option<u64>,
) -> AcpAuthStatus {
    parse_cli_auth_status(harness_id, &out, checked_at_ms)
}

pub(crate) async fn start_auth(
    state: &ProxyState,
    req: AcpProxyAuthStartReq,
) -> Result<AcpAuthAttempt, String> {
    let spec = req
        .harness
        .auth
        .clone()
        .ok_or_else(|| "Harness does not declare an interactive login flow".to_owned())?;
    if let Some(method_id) = spec.acp_auth_method.clone() {
        return acp_auth::start_auth(state, req, &spec, &method_id).await;
    }
    if spec.challenge_kind == AcpAuthChallengeKind::Secret || spec.login_args.is_empty() {
        return Err("Harness uses secret key authentication rather than interactive login".to_owned());
    }
    let command_guard = state.command_lock(&req.harness.command).read_owned().await;
    ensure_cli_installed(&req.harness.command, &spec).await?;
    let attempt_id = format!("auth_{}", random_hex_secret()?);
    let timeout_secs = req.timeout_secs.unwrap_or(DEFAULT_AUTH_TIMEOUT_SECS).clamp(30, 900);
    let extra = &req.harness.launch.extra_path_dirs;
    let mut child = spawn_login_command(&req.harness.command, &spec.login_args, &req.harness.id, extra)?;
    let stdin = child.stdin.take();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let snapshot = AcpAuthAttempt {
        attempt_id: attempt_id.clone(),
        harness_id: req.harness.id.clone(),
        host_id: String::new(),
        challenge_kind: spec.challenge_kind,
        state: AcpAuthState::Pending,
        verification_url: None,
        user_code: None,
        identity: None,
        detail: Some("Starting sign-in...".to_owned()),
    };
    let record = Arc::new(Mutex::new(AuthAttemptRecord {
        command_guard: Some(Arc::new(command_guard)),
        snapshot: snapshot.clone(),
        output: String::new(),
        stdin,
        child: Some(child),
        cancel_tx: None,
        remote_oauth: None,
        expires_at: Instant::now() + Duration::from_secs(timeout_secs),
    }));
    state.insert_auth_attempt(attempt_id.clone(), record.clone()).await;
    if let Some(out) = stdout {
        spawn_output_pump(record.clone(), out);
    }
    if let Some(err) = stderr {
        spawn_output_pump(record.clone(), err);
    }
    wait_for_challenge(&record, spec.challenge_kind, INITIAL_WAIT_MS).await;
    refresh_attempt_exit(&record).await;
    let snap = record.lock().await.snapshot.clone();
    if snap.state == AcpAuthState::SignedIn {
        state.evict_warm_for_harness(&snap.harness_id).await;
    }
    Ok(snap)
}

pub(crate) async fn poll_auth(state: &ProxyState, attempt_id: &str) -> Result<AcpAuthAttempt, String> {
    let Some(record) = state.get_auth_attempt(attempt_id).await else {
        return Err("Auth attempt not found or expired".to_owned());
    };
    let (_reader, remote, was_pending) = {
        let guard = record.lock().await;
        (
            guard.command_guard.clone(),
            guard.remote_oauth.clone(),
            guard.snapshot.state == AcpAuthState::Pending,
        )
    };
    if let Some(remote) = remote {
        let mut snap = record.lock().await.snapshot.clone();
        if snap.state == AcpAuthState::Pending {
            integrations::poll_remote_oauth(state, &remote, &mut snap).await?;
            let mut guard = record.lock().await;
            guard.snapshot = snap.clone();
            if snap.state != AcpAuthState::Pending {
                guard.remote_oauth = None;
                guard.command_guard = None;
            }
            drop(guard);
            if snap.state == AcpAuthState::SignedIn {
                state.evict_warm_for_harness(&snap.harness_id).await;
            }
        }
        return Ok(snap);
    }
    refresh_attempt_exit(&record).await;
    let snap = record.lock().await.snapshot.clone();
    if was_pending && snap.state == AcpAuthState::SignedIn {
        state.evict_warm_for_harness(&snap.harness_id).await;
    }
    Ok(snap)
}

pub(crate) async fn respond_auth(
    state: &ProxyState,
    attempt_id: &str,
    response: &str,
) -> Result<AcpAuthAttempt, String> {
    let trimmed = response.trim();
    if trimmed.is_empty() {
        return Err("Response code must not be empty".to_owned());
    }
    let Some(record) = state.get_auth_attempt(attempt_id).await else {
        return Err("Auth attempt not found or expired".to_owned());
    };
    let (_reader, remote) = {
        let guard = record.lock().await;
        (guard.command_guard.clone(), guard.remote_oauth.clone())
    };
    if let Some(remote) = remote {
        return respond_remote_oauth(state, &record, &remote, trimmed).await;
    }
    if let Some(local_url) = parse_loopback_callback_url(trimmed) {
        return respond_loopback(state, &record, &local_url).await;
    }
    write_stdin_response(&record, trimmed).await?;
    wait_for_exit(&record, RESPOND_WAIT_MS).await;
    refresh_attempt_exit(&record).await;
    let snap = record.lock().await.snapshot.clone();
    if snap.state == AcpAuthState::SignedIn {
        state.evict_warm_for_harness(&snap.harness_id).await;
    }
    Ok(snap)
}

async fn respond_remote_oauth(
    state: &ProxyState,
    record: &Arc<Mutex<AuthAttemptRecord>>,
    remote: &RemoteOAuthAttempt,
    code: &str,
) -> Result<AcpAuthAttempt, String> {
    let mut snap = record.lock().await.snapshot.clone();
    integrations::complete_remote_oauth(state, remote, code, &mut snap).await?;
    let mut guard = record.lock().await;
    guard.snapshot = snap.clone();
    if snap.state != AcpAuthState::Pending {
        guard.remote_oauth = None;
        guard.command_guard = None;
    }
    drop(guard);
    if snap.state == AcpAuthState::SignedIn {
        state.evict_warm_for_harness(&snap.harness_id).await;
    }
    Ok(snap)
}

async fn respond_loopback(
    state: &ProxyState,
    record: &Arc<Mutex<AuthAttemptRecord>>,
    local_url: &str,
) -> Result<AcpAuthAttempt, String> {
    record.lock().await.snapshot.detail = Some("Completing browser callback...".to_owned());
    replay_loopback_callback(local_url).await?;
    wait_for_exit(record, LOOPBACK_WAIT_MS).await;
    refresh_attempt_exit(record).await;
    let snap = record.lock().await.snapshot.clone();
    if snap.state == AcpAuthState::SignedIn {
        state.evict_warm_for_harness(&snap.harness_id).await;
    }
    Ok(snap)
}

async fn write_stdin_response(
    record: &Arc<Mutex<AuthAttemptRecord>>,
    trimmed: &str,
) -> Result<(), String> {
    let mut guard = record.lock().await;
    let Some(stdin) = guard.stdin.as_mut() else {
        return Err("Login process is no longer accepting input".to_owned());
    };
    let line = format!("{trimmed}\n");
    stdin
        .write_all(line.as_bytes())
        .await
        .map_err(|err| format!("Failed sending response to login CLI: {err}"))?;
    let _ = stdin.flush().await;
    guard.snapshot.detail = Some("Verifying sign-in...".to_owned());
    Ok(())
}

pub(crate) fn parse_loopback_callback_url(raw: &str) -> Option<String> {
    let (scheme, after) = raw.split_once("://")?;
    if scheme != "http" {
        return None;
    }
    let rest = after
        .strip_prefix("127.0.0.1:")
        .or_else(|| after.strip_prefix("localhost:"))?;
    let (port_str, tail) = rest.split_once('/')?;
    let port: u16 = port_str.parse().ok()?;
    if port == 0 {
        return None;
    }
    Some(format!("{scheme}://127.0.0.1:{port}/{tail}"))
}

pub(crate) async fn replay_loopback_callback(url: &str) -> Result<(), String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|err| format!("Failed building callback client: {err}"))?;
    let mut current = url.to_owned();
    for _ in 0..5 {
        let resp = client
            .get(&current)
            .send()
            .await
            .map_err(|err| format!("Failed delivering local OAuth callback: {err}"))?;
        let status = resp.status().as_u16();
        if (300..400).contains(&status) {
            let Some(next) = resolve_loopback_redirect(&current, &resp) else {
                return Ok(());
            };
            current = next;
            continue;
        }
        if status >= 400 {
            let body = resp.text().await.unwrap_or_default();
            let detail = first_error_line(&strip_ansi(&body))
                .unwrap_or_else(|| format!("HTTP {status}"));
            return Err(format!("Local OAuth callback failed: {detail}"));
        }
        return Ok(());
    }
    Ok(())
}

fn resolve_loopback_redirect(current: &str, resp: &reqwest::Response) -> Option<String> {
    let location = resp
        .headers()
        .get(reqwest::header::LOCATION)?
        .to_str()
        .ok()?
        .trim();
    if location.is_empty() {
        return None;
    }
    if let Some(abs) = parse_loopback_callback_url(location) {
        return Some(abs);
    }
    if location.starts_with('/') {
        let (scheme, after) = current.split_once("://")?;
        let authority = after.split('/').next()?;
        return Some(format!("{scheme}://{authority}{location}"));
    }
    None
}

pub(crate) async fn cancel_auth(state: &ProxyState, attempt_id: &str) -> bool {
    let Some(record) = state.remove_auth_attempt(attempt_id).await else {
        return false;
    };
    let (_reader, remote) = {
        let mut guard = record.lock().await;
        guard.stdin = None;
        if let Some(tx) = guard.cancel_tx.take() {
            let _ = tx.send(());
        }
        if let Some(child) = guard.child.as_mut() {
            let _ = child.kill().await;
        }
        (guard.command_guard.take(), guard.remote_oauth.take())
    };
    if let Some(remote) = remote {
        integrations::cancel_remote_oauth(state, &remote).await;
    }
    true
}

pub(crate) async fn set_auth_key(req: &AcpProxyAuthKeyReq) -> Result<AcpAuthStatus, String> {
    let secret = req.secret.trim();
    if secret.is_empty() {
        return Err("Secret must not be empty".to_owned());
    }
    if !is_safe_id(&req.harness.id) {
        return Err("Invalid harness identifier".to_owned());
    }
    let env_name = req
        .harness
        .auth
        .as_ref()
        .and_then(|s| s.api_key_env.as_deref())
        .filter(|name| is_safe_env_name(name))
        .ok_or_else(|| "Harness does not declare an API key environment variable".to_owned())?;
    write_saved_env(&req.harness.id, env_name, secret)?;
    Ok(AcpAuthStatus {
        harness_id: req.harness.id.clone(),
        host_id: String::new(),
        state: AcpAuthState::SignedIn,
        identity: None,
        detail: Some("API key configured".to_owned()),
        checked_at_ms: Some(now_ms()),
    })
}

pub(crate) async fn logout_auth(req: &AcpProxyAuthStatusReq) -> Result<AcpAuthStatus, String> {
    delete_saved_env(&req.harness.id);
    if let Some(spec) = req.harness.auth.as_ref() {
        if let Some(method_id) = spec.acp_auth_method.as_deref() {
            acp_auth::logout(&req.harness, method_id).await;
        } else if !spec.logout_args.is_empty() {
            let mut cmd = Command::new(&req.harness.command);
            cmd.args(&spec.logout_args)
                .env("PATH", extended_path())
                .env("NO_COLOR", "1")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true);
            let _ =
                tokio::time::timeout(Duration::from_secs(STATUS_TIMEOUT_SECS), cmd.status()).await;
        }
    }
    Ok(AcpAuthStatus {
        harness_id: req.harness.id.clone(),
        host_id: String::new(),
        state: AcpAuthState::SignedOut,
        identity: None,
        detail: Some("Signed out".to_owned()),
        checked_at_ms: Some(now_ms()),
    })
}

pub(crate) fn apply_saved_env(cmd: &mut Command, harness_id: &str) {
    for (k, v) in load_saved_env(harness_id) {
        cmd.env(k, v);
    }
}

fn spawn_login_command(
    program: &str,
    args: &[String],
    harness_id: &str,
    extra_dirs: &[String],
) -> Result<Child, String> {
    let no_pty = std::env::var("NACHO_ACP_AUTH_NO_PTY")
        .ok()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    let resolved = resolve_binary_with(program, extra_dirs);
    let mut cmd = if !no_pty {
        build_pty_command(&resolved, args)
    } else {
        build_direct_command(&resolved, args)
    };
    cmd.env("PATH", extended_path_with(extra_dirs))
        .env("BROWSER", "none")
        .env("NO_COLOR", "1")
        .env("TERM", "xterm-256color")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    apply_saved_env(&mut cmd, harness_id);
    cmd.spawn()
        .map_err(|err| format!("Failed spawning `{program}` for sign-in: {err}"))
}

pub(crate) async fn ensure_cli_installed(
    program: &str,
    spec: &AcpHarnessAuthSpec,
) -> Result<(), String> {
    ensure_cli_installed_with(program, &[], spec).await
}

pub(crate) async fn ensure_cli_installed_with(
    program: &str,
    extra_dirs: &[String],
    spec: &AcpHarnessAuthSpec,
) -> Result<(), String> {
    if binary_exists_with(program, extra_dirs) {
        return Ok(());
    }
    let Some(install_cmd) = spec
        .install_command
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(());
    };
    let mut cmd = Command::new("sh");
    cmd.args(["-lc", install_cmd])
        .env("PATH", extended_path_with(extra_dirs))
        .env("NONINTERACTIVE", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(INSTALL_TIMEOUT_SECS), cmd.output())
        .await
        .map_err(|_| format!("Installing `{program}` timed out"))?
        .map_err(|err| format!("Failed running installer for `{program}`: {err}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = first_error_line(&strip_ansi(&stderr))
            .unwrap_or_else(|| format!("installer exited with {}", output.status));
        return Err(format!("Failed installing `{program}` on host: {detail}"));
    }
    Ok(())
}

pub(crate) fn extended_path() -> String {
    extended_path_with(&[])
}

pub(crate) fn extended_path_with(extra_dirs: &[String]) -> String {
    let base = std::env::var("PATH").unwrap_or_default();
    let home = std::env::var("HOME").ok();
    build_search_path(extra_dirs, &base, home.as_deref().map(Path::new))
}

fn build_search_path(extra_dirs: &[String], base: &str, home: Option<&Path>) -> String {
    let home = home.filter(|dir| !dir.as_os_str().is_empty());
    let (user, system): (Vec<_>, Vec<_>) = base
        .split(':')
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .partition(|dir| home.is_some_and(|h| dir.starts_with(h)));
    let mut parts: Vec<_> = extra_dirs
        .iter()
        .map(|dir| dir.trim())
        .filter(|dir| !dir.is_empty())
        .filter_map(|dir| match dir.strip_prefix("~/") {
            Some(rest) => home.map(|h| h.join(rest.trim_start_matches('/'))),
            None => Some(PathBuf::from(dir)),
        })
        .collect();
    parts.extend(user);
    if let Some(home) = home {
        for bin in [".local/bin", ".npm-global/bin", ".bun/bin", ".volta/bin", ".cargo/bin"] {
            parts.push(home.join(bin));
        }
        parts.extend(nvm_bin_dirs(home));
    }
    parts.push(PathBuf::from("/usr/local/bin"));
    parts.extend(system);
    let mut seen = HashSet::new();
    parts.iter()
        .filter(|dir| seen.insert(dir.as_path()))
        .filter_map(|dir| dir.to_str())
        .collect::<Vec<_>>()
        .join(":")
}

fn nvm_bin_dirs(home: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(home.join(".nvm/versions/node")) else {
        return Vec::new();
    };
    let mut versions = entries
        .flatten()
        .filter_map(|entry| {
            let version = node_version(entry.file_name().to_str()?)?;
            let bin = entry.path().join("bin");
            bin.is_dir().then_some((Reverse(version), bin))
        })
        .collect::<Vec<_>>();
    versions.sort_unstable();
    versions.into_iter().map(|(_, bin)| bin).collect()
}

fn node_version(name: &str) -> Option<(u64, u64, u64)> {
    let (major, rest) = name.strip_prefix('v')?.split_once('.')?;
    let (minor, patch) = rest.split_once('.')?;
    Some((major.parse().ok()?, minor.parse().ok()?, patch.parse().ok()?))
}

pub(crate) fn resolve_binary_with(program: &str, extra_dirs: &[String]) -> String {
    if program.contains('/') {
        return program.to_owned();
    }
    let mut dirs = extra_dirs.to_vec();
    dirs.push(format!("~/.{program}/bin"));
    find_binary(program, &extended_path_with(&dirs))
        .map_or_else(|| program.to_owned(), |path| path.to_string_lossy().into_owned())
}

fn find_binary(program: &str, path: &str) -> Option<PathBuf> {
    path.split(':')
        .filter(|dir| !dir.is_empty())
        .map(|dir| Path::new(dir).join(program))
        .find(|candidate| candidate.is_file())
}

pub(crate) fn binary_exists_with(program: &str, extra_dirs: &[String]) -> bool {
    if program.contains('/') {
        return Path::new(program).is_file();
    }
    let mut dirs = extra_dirs.to_vec();
    dirs.push(format!("~/.{program}/bin"));
    find_binary(program, &extended_path_with(&dirs)).is_some() || command_in_path(program)
}

fn build_direct_command(program: &str, args: &[String]) -> Command {
    let mut cmd = Command::new(program);
    cmd.args(args);
    cmd
}

#[cfg(target_os = "linux")]
fn build_pty_command(program: &str, args: &[String]) -> Command {
    if !command_in_path("script") {
        return build_direct_command(program, args);
    }
    let mut parts = Vec::with_capacity(args.len() + 1);
    parts.push(shell_quote(program));
    for arg in args {
        parts.push(shell_quote(arg));
    }
    let mut cmd = Command::new("script");
    cmd.args(["-q", "-f", "-e", "-c", &parts.join(" "), "/dev/null"]);
    cmd
}

#[cfg(target_os = "macos")]
fn build_pty_command(program: &str, args: &[String]) -> Command {
    if !command_in_path("script") {
        return build_direct_command(program, args);
    }
    let mut cmd = Command::new("script");
    cmd.arg("-q").arg("/dev/null").arg(program).args(args);
    cmd
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn build_pty_command(program: &str, args: &[String]) -> Command {
    build_direct_command(program, args)
}

fn spawn_output_pump<R: AsyncRead + Unpin + Send + 'static>(
    record: Arc<Mutex<AuthAttemptRecord>>,
    mut reader: R,
) {
    tokio::spawn(async move {
        let mut buf = [0_u8; 2048];
        while let Ok(n) = reader.read(&mut buf).await {
            if n == 0 {
                break;
            }
            let chunk = String::from_utf8_lossy(&buf[..n]);
            let mut guard = record.lock().await;
            if guard.output.len() < 16_384 {
                guard.output.push_str(&chunk);
            }
            update_snapshot_from_output(&mut guard);
        }
    });
}

fn update_snapshot_from_output(rec: &mut AuthAttemptRecord) {
    if rec.snapshot.verification_url.is_none() {
        rec.snapshot.verification_url = extract_url(&rec.output);
    }
    if rec.snapshot.challenge_kind == AcpAuthChallengeKind::EnterCodeOnSite
        && rec.snapshot.user_code.is_none()
    {
        rec.snapshot.user_code = extract_device_code(&rec.output);
    }
    if rec.snapshot.identity.is_none() {
        rec.snapshot.identity = extract_identity(&rec.output);
    }
    if rec.snapshot.verification_url.is_some() {
        rec.snapshot.detail = Some(match rec.snapshot.challenge_kind {
            AcpAuthChallengeKind::EnterCodeOnSite => {
                "Open the link and enter the code below".to_owned()
            }
            AcpAuthChallengeKind::PasteCodeBack => {
                "Open the link, authorize, and paste the code below".to_owned()
            }
            AcpAuthChallengeKind::AwaitApproval => {
                "Open the link and approve sign-in in your browser".to_owned()
            }
            AcpAuthChallengeKind::Secret => "Enter your key".to_owned(),
        });
    }
}

async fn wait_for_challenge(
    record: &Arc<Mutex<AuthAttemptRecord>>,
    kind: AcpAuthChallengeKind,
    max_ms: u64,
) {
    let deadline = Instant::now() + Duration::from_millis(max_ms);
    while Instant::now() < deadline {
        {
            let mut guard = record.lock().await;
            let exited = guard
                .child
                .as_mut()
                .and_then(|c| c.try_wait().ok().flatten())
                .is_some();
            let ready = match kind {
                AcpAuthChallengeKind::EnterCodeOnSite => {
                    guard.snapshot.verification_url.is_some() && guard.snapshot.user_code.is_some()
                }
                AcpAuthChallengeKind::PasteCodeBack | AcpAuthChallengeKind::AwaitApproval => {
                    guard.snapshot.verification_url.is_some()
                }
                AcpAuthChallengeKind::Secret => true,
            };
            if ready || exited {
                return;
            }
        }
        tokio::time::sleep(Duration::from_millis(75)).await;
    }
}

async fn wait_for_exit(record: &Arc<Mutex<AuthAttemptRecord>>, max_ms: u64) {
    let deadline = Instant::now() + Duration::from_millis(max_ms);
    while Instant::now() < deadline {
        refresh_attempt_exit(record).await;
        if record.lock().await.snapshot.state != AcpAuthState::Pending {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

pub(crate) async fn refresh_attempt_exit(record: &Arc<Mutex<AuthAttemptRecord>>) {
    let mut guard = record.lock().await;
    if guard.snapshot.state != AcpAuthState::Pending {
        return;
    }
    if Instant::now() >= guard.expires_at {
        if let Some(tx) = guard.cancel_tx.take() {
            let _ = tx.send(());
        }
        if let Some(child) = guard.child.as_mut() {
            let _ = child.kill().await;
        }
        guard.child = None;
        guard.stdin = None;
        guard.snapshot.state = AcpAuthState::Error;
        guard.snapshot.detail = Some("Sign-in timed out".to_owned());
        guard.command_guard = None;
        return;
    }
    let status = match guard.child.as_mut().and_then(|c| c.try_wait().ok().flatten()) {
        Some(status) => status,
        None => return,
    };
    guard.child = None;
    guard.stdin = None;
    guard.command_guard = None;
    update_snapshot_from_output(&mut guard);
    if status.success() {
        guard.snapshot.state = AcpAuthState::SignedIn;
        guard.snapshot.detail = Some("Signed in".to_owned());
    } else {
        guard.snapshot.state = AcpAuthState::Error;
        guard.snapshot.detail = Some(
            first_error_line(&strip_ansi(&guard.output))
                .unwrap_or_else(|| format!("Login exited with status {status}")),
        );
    }
}

fn env_dir() -> Option<PathBuf> {
    if let Ok(custom) = std::env::var("NACHO_ACP_STATE_DIR")
        && !custom.trim().is_empty()
    {
        return Some(PathBuf::from(custom).join("env"));
    }
    let home = std::env::var_os("HOME")?;
    Some(PathBuf::from(home).join(".config/nacho-acp-proxy/env"))
}

fn env_file_path(harness_id: &str) -> Option<PathBuf> {
    if !is_safe_id(harness_id) {
        return None;
    }
    Some(env_dir()?.join(format!("{harness_id}.env")))
}

fn write_saved_env(harness_id: &str, key: &str, value: &str) -> Result<(), String> {
    let path = env_file_path(harness_id)
        .ok_or_else(|| "Unable to determine secret storage path".to_owned())?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|err| format!("Failed creating config dir: {err}"))?;
    }
    let sanitized = value.replace(['\r', '\n'], "");
    std::fs::write(&path, format!("{key}={sanitized}\n"))
        .map_err(|err| format!("Failed writing secret file: {err}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

fn delete_saved_env(harness_id: &str) {
    if let Some(path) = env_file_path(harness_id) {
        let _ = std::fs::remove_file(path);
    }
}

pub(crate) fn load_saved_env(harness_id: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    let Some(path) = env_file_path(harness_id) else {
        return map;
    };
    let Ok(content) = std::fs::read_to_string(path) else {
        return map;
    };
    for line in content.lines() {
        if let Some((k, v)) = line.split_once('=')
            && is_safe_env_name(k.trim())
            && !v.trim().is_empty()
        {
            map.insert(k.trim().to_owned(), v.trim().to_owned());
        }
    }
    map
}

fn has_configured_env_secret(harness_id: &str, env_var: &str) -> bool {
    if std::env::var(env_var)
        .ok()
        .is_some_and(|v| !v.trim().is_empty())
    {
        return true;
    }
    load_saved_env(harness_id)
        .get(env_var)
        .is_some_and(|v| !v.trim().is_empty())
}

fn first_error_line(text: &str) -> Option<String> {
    text.lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty() && !contains_http_scheme(line))
        .map(|line| line.chars().take(140).collect())
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

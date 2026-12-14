use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use nacho_contracts::acp_remote::{
    AcpAuthAttempt, AcpAuthState, AcpAuthStatus, AcpHarnessAuthSpec, AcpHarnessProfile,
    AcpProxyAuthStartReq,
};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};
use tokio::sync::{Mutex, oneshot};

use crate::auth::{
    AuthAttemptRecord, apply_saved_env, binary_exists_with, ensure_cli_installed_with,
    extended_path_with, resolve_binary_with,
};
use crate::state::{ProxyState, random_hex_secret};

const RPC_STEP_TIMEOUT: Duration = Duration::from_secs(60);
const DEFAULT_COMPLETE_TIMEOUT_SECS: u64 = 600;

struct AcpAuthProc {
    child: Child,
    stdin: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
    stderr_buf: Arc<Mutex<String>>,
}

pub(crate) async fn check_status(
    harness: &AcpHarnessProfile,
    method_id: &str,
    checked_at_ms: Option<u64>,
) -> AcpAuthStatus {
    if !binary_exists_with(&harness.command, &harness.launch.extra_path_dirs) {
        return AcpAuthStatus {
            harness_id: harness.id.clone(),
            host_id: String::new(),
            state: AcpAuthState::SignedOut,
            identity: None,
            detail: Some("Not signed in".to_owned()),
            checked_at_ms,
        };
    }
    match probe_acp_status(harness, method_id).await {
        Ok((true, detail)) => AcpAuthStatus {
            harness_id: harness.id.clone(),
            host_id: String::new(),
            state: AcpAuthState::SignedIn,
            identity: None,
            detail: Some(detail),
            checked_at_ms,
        },
        Ok((false, detail)) => AcpAuthStatus {
            harness_id: harness.id.clone(),
            host_id: String::new(),
            state: AcpAuthState::SignedOut,
            identity: None,
            detail: Some(detail),
            checked_at_ms,
        },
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

async fn probe_acp_status(
    harness: &AcpHarnessProfile,
    method_id: &str,
) -> Result<(bool, String), String> {
    let mut proc = spawn_acp_proc(harness)?;
    send_initialize(&mut proc, method_id).await?;
    let res = call_rpc(&mut proc, 2, "_auth/status", json!({}), RPC_STEP_TIMEOUT).await?;
    let _ = proc.child.kill().await;
    if let Some(err) = rpc_error(&res) {
        return Err(err);
    }
    let result = res.get("result").unwrap_or(&Value::Null);
    let authed = result
        .get("authenticated")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let detail = if authed {
        "Signed in".to_owned()
    } else {
        "Not signed in".to_owned()
    };
    Ok((authed, detail))
}

pub(crate) async fn logout(harness: &AcpHarnessProfile, method_id: &str) {
    if !binary_exists_with(&harness.command, &harness.launch.extra_path_dirs) {
        return;
    }
    let Ok(mut proc) = spawn_acp_proc(harness) else {
        return;
    };
    if send_initialize(&mut proc, method_id).await.is_ok() {
        let _ = call_rpc(&mut proc, 2, "_auth/signOut", json!({}), RPC_STEP_TIMEOUT).await;
    }
    let _ = proc.child.kill().await;
}

pub(crate) async fn start_auth(
    state: &ProxyState,
    req: AcpProxyAuthStartReq,
    spec: &AcpHarnessAuthSpec,
    method_id: &str,
) -> Result<AcpAuthAttempt, String> {
    let command_guard = state.command_lock(&req.harness.command).read_owned().await;
    ensure_cli_installed_with(&req.harness.command, &req.harness.launch.extra_path_dirs, spec)
        .await?;
    let mut proc = spawn_acp_proc(&req.harness)?;
    send_initialize(&mut proc, method_id).await?;
    let start_params = json!({
        "methodId": method_id,
        "_meta": { "action": "start" }
    });
    let res = call_rpc(&mut proc, 2, "authenticate", start_params, RPC_STEP_TIMEOUT).await?;
    if let Some(err) = rpc_error(&res) {
        let _ = proc.child.kill().await;
        return Err(err);
    }
    let (sign_in_url, acp_attempt_id) = extract_delegated_start(&res, method_id)?;
    let attempt_id = format!("auth_{}", random_hex_secret()?);
    let timeout_secs = req
        .timeout_secs
        .unwrap_or(DEFAULT_COMPLETE_TIMEOUT_SECS)
        .clamp(30, 900);
    let snapshot = build_pending_snapshot(&attempt_id, &req.harness.id, spec, sign_in_url);
    let (cancel_tx, cancel_rx) = oneshot::channel();
    let record = Arc::new(Mutex::new(AuthAttemptRecord {
        command_guard: None,
        snapshot: snapshot.clone(),
        output: String::new(),
        stdin: None,
        child: None,
        cancel_tx: Some(cancel_tx),
        remote_oauth: None,
        expires_at: Instant::now() + Duration::from_secs(timeout_secs),
    }));
    state
        .insert_auth_attempt(attempt_id, record.clone())
        .await;
    spawn_completion_task(
        proc,
        record,
        CompletionSpec {
            state: state.clone(),
            harness_id: req.harness.id,
            method_id: method_id.to_owned(),
            acp_attempt_id,
            timeout: Duration::from_secs(timeout_secs),
        },
        cancel_rx,
        command_guard,
    );
    Ok(snapshot)
}

fn build_pending_snapshot(
    attempt_id: &str,
    harness_id: &str,
    spec: &AcpHarnessAuthSpec,
    sign_in_url: String,
) -> AcpAuthAttempt {
    AcpAuthAttempt {
        attempt_id: attempt_id.to_owned(),
        harness_id: harness_id.to_owned(),
        host_id: String::new(),
        challenge_kind: spec.challenge_kind,
        state: AcpAuthState::Pending,
        verification_url: Some(sign_in_url),
        user_code: None,
        identity: None,
        detail: Some("Open the link and approve sign-in in your browser".to_owned()),
    }
}

struct CompletionSpec {
    state: ProxyState,
    harness_id: String,
    method_id: String,
    acp_attempt_id: String,
    timeout: Duration,
}

fn spawn_completion_task(
    mut proc: AcpAuthProc,
    record: Arc<Mutex<AuthAttemptRecord>>,
    spec: CompletionSpec,
    cancel_rx: oneshot::Receiver<()>,
    command_guard: tokio::sync::OwnedRwLockReadGuard<()>,
) {
    tokio::spawn(async move {
        let _reader = command_guard;
        let params = json!({
            "methodId": spec.method_id,
            "_meta": {
                "action": "complete",
                "attemptId": spec.acp_attempt_id
            }
        });
        let outcome = tokio::select! {
            _ = cancel_rx => None,
            res = call_rpc(&mut proc, 3, "authenticate", params, spec.timeout) => Some(res),
        };
        let _ = proc.child.kill().await;
        let Some(res) = outcome else {
            return;
        };
        let signed_in = apply_completion_outcome(&record, res).await;
        if signed_in {
            spec.state.evict_warm_for_harness(&spec.harness_id).await;
        }
    });
}

async fn apply_completion_outcome(
    record: &Arc<Mutex<AuthAttemptRecord>>,
    res: Result<Value, String>,
) -> bool {
    let mut guard = record.lock().await;
    if guard.snapshot.state != AcpAuthState::Pending {
        return false;
    }
    match res {
        Ok(val) => match rpc_error(&val) {
            Some(err) => {
                guard.snapshot.state = AcpAuthState::Error;
                guard.snapshot.detail = Some(err);
                false
            }
            None => {
                guard.snapshot.state = AcpAuthState::SignedIn;
                guard.snapshot.detail = Some("Signed in".to_owned());
                true
            }
        },
        Err(err) => {
            guard.snapshot.state = AcpAuthState::Error;
            guard.snapshot.detail = Some(err);
            false
        }
    }
}

fn spawn_acp_proc(harness: &AcpHarnessProfile) -> Result<AcpAuthProc, String> {
    let extra = &harness.launch.extra_path_dirs;
    let mut cmd = Command::new(resolve_binary_with(&harness.command, extra));
    cmd.args(&harness.args)
        .env("PATH", extended_path_with(extra))
        .env("NO_COLOR", "1")
        .env("BROWSER", "none")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    apply_saved_env(&mut cmd, &harness.id);
    cmd.envs(&harness.launch.ephemeral_env);
    let mut child = cmd
        .spawn()
        .map_err(|err| format!("Failed spawning `{}` for sign-in: {err}", harness.command))?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| "Auth child stdin unavailable".to_owned())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "Auth child stdout unavailable".to_owned())?;
    let stderr_buf = Arc::new(Mutex::new(String::new()));
    if let Some(stderr) = child.stderr.take() {
        spawn_stderr_drain(stderr, stderr_buf.clone());
    }
    Ok(AcpAuthProc {
        child,
        stdin,
        lines: BufReader::new(stdout).lines(),
        stderr_buf,
    })
}

fn spawn_stderr_drain(mut stderr: ChildStderr, buf: Arc<Mutex<String>>) {
    tokio::spawn(async move {
        let mut chunk = [0_u8; 1024];
        while let Ok(n) = stderr.read(&mut chunk).await {
            if n == 0 {
                break;
            }
            let text = String::from_utf8_lossy(&chunk[..n]);
            let mut guard = buf.lock().await;
            if guard.len() < 8192 {
                guard.push_str(&text);
            }
        }
    });
}

async fn last_stderr_line(buf: &Arc<Mutex<String>>) -> Option<String> {
    let guard = buf.lock().await;
    guard
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| line.chars().take(180).collect())
}

async fn send_initialize(proc: &mut AcpAuthProc, method_id: &str) -> Result<(), String> {
    let mut meta = serde_json::Map::new();
    meta.insert(method_id.to_owned(), Value::Bool(true));
    let params = json!({
        "protocolVersion": 1,
        "clientCapabilities": { "_meta": Value::Object(meta) },
        "clientInfo": { "name": "nacho-acp-proxy", "version": "0.1.0" }
    });
    let res = call_rpc(proc, 1, "initialize", params, RPC_STEP_TIMEOUT).await?;
    if let Some(err) = rpc_error(&res) {
        return Err(err);
    }
    Ok(())
}

async fn call_rpc(
    proc: &mut AcpAuthProc,
    id: u64,
    method: &str,
    params: Value,
    timeout: Duration,
) -> Result<Value, String> {
    let payload = json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params
    });
    let line = format!("{payload}\n");
    proc.stdin
        .write_all(line.as_bytes())
        .await
        .map_err(|err| format!("Failed writing ACP auth request: {err}"))?;
    proc.stdin
        .flush()
        .await
        .map_err(|err| format!("Failed flushing ACP auth request: {err}"))?;
    let wait = async {
        loop {
            match proc.lines.next_line().await {
                Ok(Some(raw)) => {
                    if let Ok(val) = serde_json::from_str::<Value>(&raw)
                        && val.get("id").and_then(Value::as_u64) == Some(id)
                    {
                        return Ok(val);
                    }
                }
                Ok(None) => {
                    let detail = last_stderr_line(&proc.stderr_buf).await;
                    return Err(match detail {
                        Some(msg) => format!("ACP `{method}` exited early: {msg}"),
                        None => format!("ACP `{method}` process exited before responding"),
                    });
                }
                Err(err) => return Err(format!("ACP `{method}` read failed: {err}")),
            }
        }
    };
    match tokio::time::timeout(timeout, wait).await {
        Ok(result) => result,
        Err(_) => {
            let detail = last_stderr_line(&proc.stderr_buf).await;
            Err(match detail {
                Some(msg) => format!("ACP `{method}` timed out: {msg}"),
                None => format!("ACP `{method}` timed out"),
            })
        }
    }
}

fn extract_delegated_start(res: &Value, method_id: &str) -> Result<(String, String), String> {
    let meta = res
        .get("result")
        .and_then(|r| r.get("_meta"))
        .and_then(|m| m.get(method_id))
        .ok_or_else(|| format!("Harness did not return `{method_id}` sign-in details"))?;
    let url = meta
        .get("signInUrl")
        .or_else(|| meta.get("sign_in_url"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Sign-in URL missing from ACP auth response".to_owned())?;
    let attempt_id = meta
        .get("attemptId")
        .or_else(|| meta.get("attempt_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Attempt ID missing from ACP auth response".to_owned())?;
    Ok((url.to_owned(), attempt_id.to_owned()))
}

fn rpc_error(val: &Value) -> Option<String> {
    let err = val.get("error")?;
    let msg = err
        .get("message")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("ACP authentication error");
    Some(msg.to_owned())
}

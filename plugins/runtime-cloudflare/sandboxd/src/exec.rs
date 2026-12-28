use std::collections::BTreeMap;
use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::sse::{Event, KeepAlive, Sse};
use futures_util::Stream;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;

use crate::git_env::{self, HelperReq};
use crate::state::{AppState, safe_rel_path};

const DEFAULT_TIMEOUT_MS: u64 = 300_000;
use nacho_contracts::exec::MAX_COMMAND_TIMEOUT_MS as MAX_TIMEOUT_MS;
const BACKEND_NAME: &str = "cf-container";

#[derive(Debug, Deserialize)]
pub struct ExecReq {
    pub workspace_epoch: Option<u64>,
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub cwd: String,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub helper: Option<HelperReq>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecRes {
    pub boot_id: String,
    pub stdout: String,
    pub stderr: String,
    pub exit_code: i32,
    pub file_changes: BTreeMap<String, String>,
    pub deleted_files: Vec<String>,
    pub backend_used: String,
}

pub async fn exec_sync(
    State(state): State<AppState>,
    Json(req): Json<ExecReq>,
) -> Result<Json<ExecRes>, (StatusCode, String)> {
    validate_request(&state, &req).await?;
    let res = run_command(&state, &req, None).await;
    Ok(Json(res))
}

pub async fn exec_stream(
    State(state): State<AppState>,
    Json(req): Json<ExecReq>,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, (StatusCode, String)> {
    validate_request(&state, &req).await?;
    let (tx, rx) = mpsc::channel::<Result<Event, Infallible>>(128);
    tokio::spawn(async move {
        let res = tokio::select! {
            _ = tx.closed() => return,
            res = run_command(&state, &req, Some(tx.clone())) => res,
        };
        let frame = json!({ "type": "done", "result": res });
        let _ = tx.send(Ok(Event::default().data(frame.to_string()))).await;
    });
    Ok(Sse::new(ReceiverStream::new(rx)).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(10))
            .text("keepalive"),
    ))
}

async fn validate_request(state: &AppState, req: &ExecReq) -> Result<(), (StatusCode, String)> {
    if let Some(epoch) = req.workspace_epoch
        && (epoch == 0
            || crate::workspace::info_for_health(state.clone())
                .await
                .is_none_or(|info| info.epoch != epoch))
    {
        return Err((StatusCode::CONFLICT, "stale_epoch".into()));
    }
    git_env::validate_env(&req.env)
        .and_then(|_| git_env::validate_helper(req.helper.as_ref()))
        .and_then(|_| git_env::install_helper(req.helper.as_ref(), &req.env))
        .map_err(|err| (StatusCode::BAD_REQUEST, err))
}

fn build_shell_command(state: &AppState, req: &ExecReq) -> Command {
    let work_dir = resolve_work_dir(&state.workspace_dir, &req.cwd);
    let path_env = build_path_env(&state.cargo_home, &req.env);
    let mut cmd = Command::new("/bin/bash");
    cmd.process_group(0)
        .kill_on_drop(true)
        .arg("-c")
        .arg(&req.command)
        .current_dir(&work_dir)
        .env("CARGO_HOME", &state.cargo_home)
        .env("PATH", path_env)
        .env("TERM", "dumb")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    git_env::apply_env(&mut cmd, &req.env);
    cmd
}

async fn run_command(
    state: &AppState,
    req: &ExecReq,
    sse: Option<mpsc::Sender<Result<Event, Infallible>>>,
) -> ExecRes {
    let timeout = Duration::from_millis(
        req.timeout_ms
            .unwrap_or(DEFAULT_TIMEOUT_MS)
            .clamp(1_000, MAX_TIMEOUT_MS),
    );
    crate::gh_bridge::configure(&req.env);
    let disk = state.clone();
    let _ = tokio::task::spawn_blocking(move || crate::disk::ensure_headroom(&disk)).await;
    let mut cmd = build_shell_command(state, req);
    let child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => return failed_exec(format!("failed to spawn shell: {err}"), &state.boot_id),
    };
    let mut stdout = String::new();
    let mut stderr = String::new();
    let (exit_code, timed_out, signal_note) =
        supervise(child, timeout, sse, &mut stdout, &mut stderr).await;
    if let Some(note) = signal_note {
        append_stderr(&mut stderr, &note);
    }
    if timed_out {
        append_stderr(
            &mut stderr,
            &format!("command timed out after {}ms", timeout.as_millis()),
        );
    }
    ExecRes {
        boot_id: state.boot_id.clone(),
        stdout,
        stderr,
        exit_code,
        file_changes: BTreeMap::new(),
        deleted_files: Vec::new(),
        backend_used: BACKEND_NAME.to_owned(),
    }
}

struct Group(Option<rustix::process::Pid>);

impl Drop for Group {
    fn drop(&mut self) {
        if let Some(pid) = self.0 {
            let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
        }
    }
}

async fn supervise(
    mut child: tokio::process::Child,
    limit: Duration,
    sse: Option<mpsc::Sender<Result<Event, Infallible>>>,
    out: &mut String,
    err: &mut String,
) -> (i32, bool, Option<String>) {
    let mut group = Group(
        child
            .id()
            .and_then(|id| rustix::process::Pid::from_raw(id as i32)),
    );
    let pipes = futures_util::future::join(
        pump_stream(child.stdout.take(), "stdout", sse.clone(), out),
        pump_stream(child.stderr.take(), "stderr", sse, err),
    );
    tokio::pin!(pipes);
    let wait = tokio::time::timeout(limit, child.wait());
    tokio::pin!(wait);
    let (status, drained) = tokio::select! {
        status = &mut wait => (status, false),
        _ = &mut pipes => (wait.await, true),
    };
    let result = match status {
        Ok(Ok(exit)) => {
            group.0 = None;
            interpret_exit(exit)
        }
        Ok(Err(e)) => (1, false, Some(format!("process wait failed: {e}"))),
        Err(_) => (124, true, None),
    };
    drop(group);
    if !drained {
        let _ = tokio::time::timeout(Duration::from_millis(300), pipes).await;
    }
    result
}

async fn pump_stream<R: AsyncRead + Unpin>(
    pipe: Option<R>,
    stream_name: &'static str,
    sse: Option<mpsc::Sender<Result<Event, Infallible>>>,
    acc: &mut String,
) {
    let Some(mut reader) = pipe else {
        return;
    };
    let mut buf = [0_u8; 4096];
    while let Ok(n) = reader.read(&mut buf).await {
        if n == 0 {
            break;
        }
        let chunk = String::from_utf8_lossy(&buf[..n]).into_owned();
        acc.push_str(&chunk);
        if let Some(ref tx) = sse {
            let payload = json!({
                "type": "chunk",
                "stream": stream_name,
                "chunk": chunk,
            });
            let _ = tx
                .send(Ok(Event::default().data(payload.to_string())))
                .await;
        }
    }
}

fn build_path_env(cargo_home: &Path, env: &BTreeMap<String, String>) -> String {
    let base = std::env::var("PATH").unwrap_or_else(|_| {
        "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin".to_owned()
    });
    let cargo_bin = cargo_home.join("bin");
    let git_bin = git_env::bin_dir(env)
        .map(|dir| format!("{}:", dir.to_string_lossy()))
        .unwrap_or_default();
    format!(
        "{git_bin}/tmp/nacho-gh/bin:{}:/usr/local/cargo/bin:{base}",
        cargo_bin.to_string_lossy()
    )
}

fn resolve_work_dir(base: &Path, cwd: &str) -> PathBuf {
    let Some(rel) = safe_rel_path(cwd) else {
        return base.to_path_buf();
    };
    let candidate = base.join(rel);
    if candidate.is_dir() {
        candidate
    } else {
        base.to_path_buf()
    }
}

fn append_stderr(stderr: &mut String, line: &str) {
    if !stderr.is_empty() {
        stderr.push('\n');
    }
    stderr.push_str(line);
}

#[cfg(unix)]
fn interpret_exit(exit: std::process::ExitStatus) -> (i32, bool, Option<String>) {
    use std::os::unix::process::ExitStatusExt;
    if let Some(code) = exit.code() {
        return (code, false, None);
    }
    if let Some(sig) = exit.signal() {
        let hint = if sig == 9 {
            " (SIGKILL / possible OOM)"
        } else {
            ""
        };
        return (
            128 + sig,
            false,
            Some(format!("process terminated by signal {sig}{hint}")),
        );
    }
    (1, false, Some("process terminated unexpectedly".to_owned()))
}

#[cfg(not(unix))]
fn interpret_exit(exit: std::process::ExitStatus) -> (i32, bool, Option<String>) {
    (exit.code().unwrap_or(1), false, None)
}

fn failed_exec(stderr: String, boot_id: &str) -> ExecRes {
    ExecRes {
        boot_id: boot_id.to_owned(),
        stdout: String::new(),
        stderr,
        exit_code: 1,
        file_changes: BTreeMap::new(),
        deleted_files: Vec::new(),
        backend_used: BACKEND_NAME.to_owned(),
    }
}

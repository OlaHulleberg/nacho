use std::collections::BTreeMap;
use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use axum::Json;
use axum::extract::State;
use axum::response::sse::{Event, Sse};
use futures_util::Stream;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;

use crate::changes::collect_delta;
use crate::state::{AppState, safe_rel_path};

const DEFAULT_TIMEOUT_MS: u64 = 300_000;
const MAX_TIMEOUT_MS: u64 = 600_000;
const BACKEND_NAME: &str = "cf-container";

#[derive(Debug, Deserialize)]
pub struct ExecReq {
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub cwd: String,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecRes {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: i32,
    pub file_changes: BTreeMap<String, String>,
    pub deleted_files: Vec<String>,
    pub backend_used: String,
}

pub async fn exec_sync(State(state): State<AppState>, Json(req): Json<ExecReq>) -> Json<ExecRes> {
    let res = run_command(&state, &req, None).await;
    Json(res)
}

pub async fn exec_stream(
    State(state): State<AppState>,
    Json(req): Json<ExecReq>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let (tx, rx) = mpsc::channel::<Result<Event, Infallible>>(128);
    tokio::spawn(async move {
        let res = run_command(&state, &req, Some(tx.clone())).await;
        let frame = json!({ "type": "done", "result": res });
        let _ = tx.send(Ok(Event::default().data(frame.to_string()))).await;
    });
    Sse::new(ReceiverStream::new(rx))
}

async fn run_command(
    state: &AppState,
    req: &ExecReq,
    sse: Option<mpsc::Sender<Result<Event, Infallible>>>,
) -> ExecRes {
    let work_dir = resolve_work_dir(&state.workspace_dir, &req.cwd);
    let timeout = Duration::from_millis(
        req.timeout_ms
            .unwrap_or(DEFAULT_TIMEOUT_MS)
            .clamp(1_000, MAX_TIMEOUT_MS),
    );
    let path_env = build_path_env(&state.cargo_home);
    let mut cmd = Command::new("/bin/bash");
    cmd.arg("-c")
        .arg(&req.command)
        .current_dir(&work_dir)
        .env("CARGO_HOME", &state.cargo_home)
        .env("PATH", path_env)
        .env("TERM", "dumb")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in &req.env {
        cmd.env(k, v);
    }
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => return failed_exec(format!("failed to spawn shell: {err}")),
    };
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let out_task = tokio::spawn(pump_stream(stdout_pipe, "stdout", sse.clone()));
    let err_task = tokio::spawn(pump_stream(stderr_pipe, "stderr", sse));
    let status = tokio::time::timeout(timeout, child.wait()).await;
    let (exit_code, timed_out) = match status {
        Ok(Ok(exit)) => (exit.code().unwrap_or(1), false),
        Ok(Err(_)) => (1, false),
        Err(_) => {
            let _ = child.kill().await;
            (124, true)
        }
    };
    let stdout = out_task.await.unwrap_or_default();
    let mut stderr = err_task.await.unwrap_or_default();
    if timed_out {
        if !stderr.is_empty() {
            stderr.push('\n');
        }
        stderr.push_str(&format!("command timed out after {}ms", timeout.as_millis()));
    }
    let (file_changes, deleted_files) = collect_delta(state).await;
    if !state.workspace_dir.join(".git").exists() {
        state.refresh_baseline().await;
    }
    ExecRes {
        stdout,
        stderr,
        exit_code,
        file_changes,
        deleted_files,
        backend_used: BACKEND_NAME.to_owned(),
    }
}

async fn pump_stream<R: AsyncRead + Unpin>(
    pipe: Option<R>,
    stream_name: &'static str,
    sse: Option<mpsc::Sender<Result<Event, Infallible>>>,
) -> String {
    let Some(mut reader) = pipe else {
        return String::new();
    };
    let mut acc = String::new();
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
    acc
}

fn build_path_env(cargo_home: &Path) -> String {
    let base = std::env::var("PATH").unwrap_or_else(|_| {
        "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin".to_owned()
    });
    let cargo_bin = cargo_home.join("bin");
    format!(
        "{}:/usr/local/cargo/bin:{base}",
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

fn failed_exec(stderr: String) -> ExecRes {
    ExecRes {
        stdout: String::new(),
        stderr,
        exit_code: 1,
        file_changes: BTreeMap::new(),
        deleted_files: Vec::new(),
        backend_used: BACKEND_NAME.to_owned(),
    }
}

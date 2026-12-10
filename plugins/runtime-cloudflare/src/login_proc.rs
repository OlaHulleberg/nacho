use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nacho_contracts::browser_auth::OpenUrlReq;
use nacho_contracts::services;
use nacho_contracts::ui::UiActionRes;
use nacho_kernel::Context;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::oneshot;

use crate::api;
use crate::auth;
use crate::host::{Host, HostError, call_void};
use crate::native::ContextHost;
use crate::provision;

const AUTH_URL_TIMEOUT: Duration = Duration::from_secs(45);
const BIND_SETTLE_DELAY: Duration = Duration::from_millis(250);
const LOGIN_WAIT_TIMEOUT: Duration = Duration::from_secs(600);
const SHUTDOWN_WAIT_TIMEOUT: Duration = Duration::from_secs(2);

struct ActiveLogin {
    auth_url: String,
    pid: Option<u32>,
    cancel_tx: Option<oneshot::Sender<()>>,
    done_rx: Option<oneshot::Receiver<()>>,
}

impl Drop for ActiveLogin {
    fn drop(&mut self) {
        if let Some(pid) = self.pid.take() {
            kill_process_group(pid);
        }
    }
}

struct SpawnedLogin {
    child: Child,
    auth_url: String,
    last_error: Arc<Mutex<String>>,
}

struct WatchContext {
    ctx: Context,
    active: Arc<Mutex<Option<ActiveLogin>>>,
    last_error: Arc<Mutex<String>>,
}

#[derive(Clone, Default)]
pub(crate) struct LoginManager {
    active: Arc<Mutex<Option<ActiveLogin>>>,
}

impl LoginManager {
    pub(crate) fn shutdown(&self) {
        let _ = self.take_and_cancel();
    }

    pub(crate) async fn shutdown_and_wait(&self) {
        if let Some(done_rx) = self.take_and_cancel() {
            let _ = tokio::time::timeout(SHUTDOWN_WAIT_TIMEOUT, done_rx).await;
        }
    }

    fn take_and_cancel(&self) -> Option<oneshot::Receiver<()>> {
        let mut previous = self
            .active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()?;
        if let Some(tx) = previous.cancel_tx.take() {
            let _ = tx.send(());
        }
        previous.done_rx.take()
    }

    pub(crate) async fn start(&self, ctx: Context) -> Result<UiActionRes, HostError> {
        let host = ContextHost::new(ctx.clone());
        api::mark_signing_in(&host).await?;
        if let Some(account) = provision::whoami(&host).await? {
            return api::provision_and_finish(&host, account).await;
        }
        self.shutdown_and_wait().await;
        let spawned = match spawn_and_capture_url().await {
            Ok(spawned) => spawned,
            Err(err) => return api::fail(&host, err.message).await,
        };
        let auth_url = spawned.auth_url;
        let pid = spawned.child.id();
        api::register_auth_prompt(&host, auth_url.clone(), None).await?;
        let opened = open_browser_best_effort(&host, &auth_url).await;
        let (cancel_tx, cancel_rx) = oneshot::channel();
        let (done_tx, done_rx) = oneshot::channel();
        *self.active.lock().unwrap_or_else(|e| e.into_inner()) = Some(ActiveLogin {
            auth_url: auth_url.clone(),
            pid,
            cancel_tx: Some(cancel_tx),
            done_rx: Some(done_rx),
        });
        let watch = WatchContext {
            ctx,
            active: Arc::clone(&self.active),
            last_error: spawned.last_error,
        };
        tokio::spawn(watch_login_process(watch, spawned.child, cancel_rx, done_tx));
        let message = if opened {
            "Opened Cloudflare sign-in in your browser."
        } else {
            "Open the Cloudflare sign-in link in Settings -> Runtimes to continue."
        };
        Ok(UiActionRes {
            ok: true,
            message: Some(message.to_owned()),
            data: json!({ "auth_url": auth_url, "browser_opened": opened }),
        })
    }

    pub(crate) async fn submit_callback(
        &self,
        ctx: Context,
        payload: Value,
    ) -> Result<UiActionRes, HostError> {
        let active_url = self
            .active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|login| login.auth_url.clone());
        let host = ContextHost::new(ctx);
        api::submit_auth_callback_with_url(&host, &payload, active_url).await
    }

    pub(crate) async fn cancel(&self, ctx: Context) -> Result<UiActionRes, HostError> {
        self.shutdown_and_wait().await;
        let host = ContextHost::new(ctx);
        api::cancel_auth(&host).await
    }
}

async fn open_browser_best_effort<H: Host>(host: &H, url: &str) -> bool {
    let req = OpenUrlReq {
        url: url.to_owned(),
    };
    call_void(host, services::BROWSER_AUTH, "open_url", &req)
        .await
        .is_ok()
}

async fn spawn_and_capture_url() -> Result<SpawnedLogin, HostError> {
    let login_cmd = provision::wrangler_shell_command("login --browser=false", true);
    let mut cmd = Command::new("sh");
    cmd.arg("-c")
        .arg(&login_cmd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);
    let mut child = cmd
        .spawn()
        .map_err(|err| HostError::new("cloudflare_auth", format!("Failed to start wrangler: {err}")))?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let last_error = Arc::new(Mutex::new(String::new()));
    let captured = tokio::time::timeout(
        AUTH_URL_TIMEOUT,
        read_auth_url(stdout, stderr, Arc::clone(&last_error)),
    )
    .await;
    match captured {
        Ok(Ok(url)) => {
            verify_callback_listener(&mut child, &last_error).await?;
            Ok(SpawnedLogin {
                child,
                auth_url: url,
                last_error,
            })
        }
        Ok(Err(msg)) => {
            kill_child_tree(&mut child).await;
            Err(HostError::new("cloudflare_auth", msg))
        }
        Err(_) => {
            kill_child_tree(&mut child).await;
            Err(HostError::new(
                "cloudflare_auth",
                "Timed out waiting for wrangler login to print a Cloudflare sign-in URL.",
            ))
        }
    }
}

async fn verify_callback_listener(
    child: &mut Child,
    last_error: &Arc<Mutex<String>>,
) -> Result<(), HostError> {
    tokio::time::sleep(BIND_SETTLE_DELAY).await;
    if let Ok(Some(status)) = child.try_wait() {
        let detail = last_error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let msg = if detail.is_empty() {
            format!("Cloudflare sign-in exited early ({status}).")
        } else {
            detail
        };
        return Err(HostError::new("cloudflare_auth", msg));
    }
    Ok(())
}

async fn read_auth_url<O, E>(
    stdout: Option<O>,
    stderr: Option<E>,
    last_error: Arc<Mutex<String>>,
) -> Result<String, String>
where
    O: AsyncRead + Unpin + Send + 'static,
    E: AsyncRead + Unpin + Send + 'static,
{
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    if let Some(out) = stdout {
        spawn_line_reader(out, tx.clone(), Arc::clone(&last_error));
    }
    if let Some(err) = stderr {
        spawn_line_reader(err, tx.clone(), Arc::clone(&last_error));
    }
    drop(tx);
    let mut last_line = String::new();
    while let Some(line) = rx.recv().await {
        if let Some(url) = auth::extract_cloudflare_auth_url(&line) {
            return Ok(url);
        }
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            last_line = trimmed.to_owned();
        }
    }
    if last_line.is_empty() {
        Err("wrangler login exited before printing a Cloudflare sign-in URL.".to_owned())
    } else {
        Err(last_line)
    }
}

fn spawn_line_reader<R: AsyncRead + Unpin + Send + 'static>(
    reader: R,
    tx: tokio::sync::mpsc::UnboundedSender<String>,
    last_error: Arc<Mutex<String>>,
) {
    tokio::spawn(async move {
        let mut lines = BufReader::new(reader).lines();
        let mut forward = true;
        while let Ok(Some(line)) = lines.next_line().await {
            let trimmed = line.trim();
            if !trimmed.is_empty()
                && (trimmed.contains("[ERROR]")
                    || trimmed.contains("Error:")
                    || trimmed.contains("not found")
                    || trimmed.contains("already in use"))
            {
                *last_error.lock().unwrap_or_else(|e| e.into_inner()) = trimmed.to_owned();
            }
            if forward && tx.send(line).is_err() {
                forward = false;
            }
        }
    });
}

async fn kill_child_tree(child: &mut Child) {
    if let Some(pid) = child.id() {
        kill_process_group(pid);
    }
    let _ = child.kill().await;
    let _ = child.wait().await;
}

#[cfg(unix)]
fn kill_process_group(pid: u32) {
    let target = format!("-{pid}");
    let _ = std::process::Command::new("kill")
        .args(["-KILL", &target])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(not(unix))]
fn kill_process_group(_pid: u32) {}

async fn watch_login_process(
    watch: WatchContext,
    mut child: Child,
    cancel_rx: oneshot::Receiver<()>,
    done_tx: oneshot::Sender<()>,
) {
    let outcome = tokio::select! {
        res = child.wait() => Some(res),
        _ = cancel_rx => {
            kill_child_tree(&mut child).await;
            None
        }
        _ = tokio::time::sleep(LOGIN_WAIT_TIMEOUT) => {
            kill_child_tree(&mut child).await;
            clear_active(&watch.active);
            let host = ContextHost::new(watch.ctx);
            let _ = api::cancel_auth(&host).await;
            let _ = done_tx.send(());
            return;
        }
    };
    clear_active(&watch.active);
    let _ = done_tx.send(());
    let Some(status) = outcome else {
        return;
    };
    let host = ContextHost::new(watch.ctx);
    match status {
        Ok(exit) if exit.success() => {
            let _ = api::complete_after_login(&host).await;
        }
        Ok(exit) => {
            let detail = watch
                .last_error
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let msg = if detail.is_empty() {
                format!("Cloudflare sign-in exited with status {exit}.")
            } else {
                detail
            };
            let _ = api::fail(&host, msg).await;
        }
        Err(err) => {
            let _ = api::fail(&host, format!("Cloudflare sign-in failed: {err}")).await;
        }
    }
}

fn clear_active(active: &Arc<Mutex<Option<ActiveLogin>>>) {
    if let Some(mut entry) = active.lock().unwrap_or_else(|e| e.into_inner()).take() {
        entry.pid = None;
    }
}

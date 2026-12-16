use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use nacho_contracts::acp_remote::AcpHarnessProfile;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};
use tokio::sync::{Mutex, Semaphore};
use tokio::time::Instant;

use crate::{acp_stdio, auth};

const MAX_STDERR_BYTES: usize = 8_192;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum ProbeProtocol {
    AcpStdio,
    ControlStream,
    JsonRpcServer,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct BinaryFingerprint {
    pub resolved_path: String,
    pub mtime_ns: u128,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct ProbePoolKey {
    pub harness_id: String,
    pub protocol: ProbeProtocol,
    pub binary: BinaryFingerprint,
    pub args: Vec<String>,
    pub env_fingerprint: Vec<(String, String)>,
}

pub(crate) struct ProbeSpec<'a> {
    pub harness: &'a AcpHarnessProfile,
    pub protocol: ProbeProtocol,
    pub args: &'a [String],
    pub timeout: Duration,
}

#[derive(Debug)]
pub(crate) enum ProbeError {
    Transport(String),
    Application(String),
}

impl ProbeError {
    pub(crate) fn into_message(self) -> String {
        match self {
            Self::Transport(msg) | Self::Application(msg) => msg,
        }
    }
}

pub(crate) struct WarmProbeProcess {
    pub child: Child,
    pub stdin: ChildStdin,
    pub lines: Lines<BufReader<ChildStdout>>,
    pub stderr_buf: Arc<Mutex<String>>,
    pub next_rpc_id: u64,
    pub last_used: Instant,
    pub init_payload: Option<Value>,
    pub init_observed_at: Option<Instant>,
    pub acp_session_id: Option<String>,
}

impl WarmProbeProcess {
    pub(crate) fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    pub(crate) fn next_id(&mut self) -> u64 {
        let id = self.next_rpc_id;
        self.next_rpc_id += 1;
        id
    }

    pub(crate) async fn write_line(&mut self, payload: &Value) -> Result<(), ProbeError> {
        let line = format!("{payload}\n");
        self.stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|e| ProbeError::Transport(format!("failed writing probe request: {e}")))?;
        self.stdin
            .flush()
            .await
            .map_err(|e| ProbeError::Transport(format!("failed flushing probe request: {e}")))
    }

    pub(crate) async fn wait_matching<P>(
        &mut self,
        timeout: Duration,
        label: &str,
        predicate: P,
    ) -> Result<Value, ProbeError>
    where
        P: Fn(&Value) -> bool,
    {
        let future = async {
            loop {
                match self.lines.next_line().await {
                    Ok(Some(raw)) => {
                        if let Ok(val) = serde_json::from_str::<Value>(&raw)
                            && predicate(&val)
                        {
                            return Ok(val);
                        }
                    }
                    Ok(None) => {
                        let detail = self.last_stderr_line().await;
                        let msg = match detail {
                            Some(d) => format!("{label} exited early: {d}"),
                            None => format!("{label} exited before responding"),
                        };
                        return Err(ProbeError::Transport(msg));
                    }
                    Err(e) => return Err(ProbeError::Transport(format!("{label} read error: {e}"))),
                }
            }
        };
        match tokio::time::timeout(timeout, future).await {
            Ok(res) => res,
            Err(_) => {
                let detail = self.last_stderr_line().await;
                let msg = match detail {
                    Some(d) => format!("{label} timed out: {d}"),
                    None => format!("{label} timed out"),
                };
                Err(ProbeError::Transport(msg))
            }
        }
    }

    pub(crate) async fn fire_and_forget_acp_cleanup(&mut self, sid: &str) {
        let close_id = self.next_id();
        let close = json!({
            "jsonrpc": "2.0",
            "id": close_id,
            "method": "session/close",
            "params": { "sessionId": sid },
        });
        if self.write_line(&close).await.is_err() {
            return;
        }
        let delete_id = self.next_id();
        let del = json!({
            "jsonrpc": "2.0",
            "id": delete_id,
            "method": "session/delete",
            "params": { "sessionId": sid },
        });
        let _ = self.write_line(&del).await;
    }

    pub(crate) async fn last_stderr_line(&self) -> Option<String> {
        let guard = self.stderr_buf.lock().await;
        guard
            .lines()
            .rev()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .map(|line| line.chars().take(180).collect())
    }
}

type PoolSlot = Arc<Mutex<Option<WarmProbeProcess>>>;

#[derive(Clone)]
pub(crate) struct ProbePool {
    entries: Arc<Mutex<HashMap<ProbePoolKey, PoolSlot>>>,
    cold_spawn_sem: Arc<Semaphore>,
}

pub(crate) type ProbeFuture<'a, T> =
    Pin<Box<dyn Future<Output = Result<T, ProbeError>> + Send + 'a>>;

impl ProbePool {
    pub(crate) fn new(cold_spawn_sem: Arc<Semaphore>) -> Self {
        Self {
            entries: Arc::new(Mutex::new(HashMap::new())),
            cold_spawn_sem,
        }
    }

    pub(crate) async fn run<T, F>(&self, spec: ProbeSpec<'_>, op: F) -> Result<T, String>
    where
        F: for<'a> Fn(&'a mut WarmProbeProcess, bool) -> ProbeFuture<'a, T>,
    {
        let key = build_pool_key(spec.harness, spec.protocol, spec.args);
        let slot = self.acquire_slot(key).await;
        let mut guard = slot.lock().await;
        if let Some(mut proc) = guard.take() {
            if proc.is_alive() {
                match op(&mut proc, true).await {
                    Ok(value) => {
                        store_if_alive(&mut guard, proc);
                        return Ok(value);
                    }
                    Err(ProbeError::Application(msg)) => {
                        store_if_alive(&mut guard, proc);
                        return Err(msg);
                    }
                    Err(ProbeError::Transport(_)) => {
                        let _ = proc.child.kill().await;
                    }
                }
            } else {
                let _ = proc.child.kill().await;
            }
        }
        self.run_cold(&mut guard, &spec, op).await
    }

    async fn run_cold<T, F>(
        &self,
        guard: &mut Option<WarmProbeProcess>,
        spec: &ProbeSpec<'_>,
        op: F,
    ) -> Result<T, String>
    where
        F: for<'a> Fn(&'a mut WarmProbeProcess, bool) -> ProbeFuture<'a, T>,
    {
        let permit = self
            .cold_spawn_sem
            .acquire()
            .await
            .map_err(|_| "cold spawn semaphore closed".to_owned())?;
        let mut proc = spawn_and_init(spec)
            .await
            .map_err(ProbeError::into_message)?;
        drop(permit);
        match op(&mut proc, false).await {
            Ok(value) => {
                store_if_alive(guard, proc);
                Ok(value)
            }
            Err(ProbeError::Application(msg)) => {
                store_if_alive(guard, proc);
                Err(msg)
            }
            Err(ProbeError::Transport(msg)) => {
                let _ = proc.child.kill().await;
                Err(msg)
            }
        }
    }

    async fn acquire_slot(&self, key: ProbePoolKey) -> PoolSlot {
        let (slot, stale) = {
            let mut map = self.entries.lock().await;
            if let Some(existing) = map.get(&key) {
                return Arc::clone(existing);
            }
            let stale_keys: Vec<ProbePoolKey> = map
                .keys()
                .filter(|k| k.harness_id == key.harness_id && k.protocol == key.protocol)
                .cloned()
                .collect();
            let stale: Vec<PoolSlot> = stale_keys
                .into_iter()
                .filter_map(|k| map.remove(&k))
                .collect();
            let slot = Arc::new(Mutex::new(None));
            map.insert(key, Arc::clone(&slot));
            (slot, stale)
        };
        kill_unlocked_slots(stale).await;
        slot
    }

    pub(crate) async fn evict_harness(&self, harness_id: &str) {
        let slots: Vec<PoolSlot> = {
            let mut map = self.entries.lock().await;
            let keys: Vec<ProbePoolKey> = map
                .keys()
                .filter(|k| k.harness_id == harness_id)
                .cloned()
                .collect();
            keys.into_iter().filter_map(|k| map.remove(&k)).collect()
        };
        kill_unlocked_slots(slots).await;
    }

    pub(crate) async fn reap_idle(&self, max_idle: Duration) {
        let now = Instant::now();
        let snapshot: Vec<(ProbePoolKey, PoolSlot)> = {
            let map = self.entries.lock().await;
            map.iter().map(|(k, v)| (k.clone(), Arc::clone(v))).collect()
        };
        let mut stale_keys = Vec::new();
        for (key, slot) in snapshot {
            let Ok(mut guard) = slot.try_lock() else {
                continue;
            };
            let should_evict = match guard.as_mut() {
                Some(proc) => !proc.is_alive() || now.saturating_duration_since(proc.last_used) >= max_idle,
                None => true,
            };
            if should_evict {
                if let Some(mut proc) = guard.take() {
                    let _ = proc.child.kill().await;
                }
                drop(guard);
                stale_keys.push((key, slot));
            }
        }
        if !stale_keys.is_empty() {
            let mut map = self.entries.lock().await;
            for (key, slot) in stale_keys {
                if map.get(&key).is_some_and(|cur| Arc::ptr_eq(cur, &slot)) {
                    map.remove(&key);
                }
            }
        }
    }

    #[cfg(test)]
    pub(crate) async fn warm_pid(&self, harness_id: &str) -> Option<u32> {
        let slots: Vec<PoolSlot> = {
            let map = self.entries.lock().await;
            map.iter()
                .filter(|(k, _)| k.harness_id == harness_id)
                .map(|(_, v)| Arc::clone(v))
                .collect()
        };
        for slot in slots {
            if let Ok(guard) = slot.try_lock()
                && let Some(proc) = guard.as_ref()
            {
                return proc.child.id();
            }
        }
        None
    }
}

fn store_if_alive(slot: &mut Option<WarmProbeProcess>, mut proc: WarmProbeProcess) {
    proc.last_used = Instant::now();
    if proc.is_alive() {
        *slot = Some(proc);
    }
}

async fn kill_unlocked_slots(slots: Vec<PoolSlot>) {
    for slot in slots {
        if let Ok(mut guard) = slot.try_lock()
            && let Some(mut proc) = guard.take()
        {
            let _ = proc.child.kill().await;
        }
    }
}

pub(crate) fn binary_fingerprint(command: &str, extra_dirs: &[String]) -> BinaryFingerprint {
    let resolved = auth::resolve_binary_with(command, extra_dirs);
    let canonical = std::fs::canonicalize(&resolved)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or(resolved);
    let (mtime_ns, size) = std::fs::metadata(&canonical)
        .map(|meta| {
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos());
            (mtime, meta.len())
        })
        .unwrap_or((0, 0));
    BinaryFingerprint {
        resolved_path: canonical,
        mtime_ns,
        size,
    }
}

pub(crate) fn env_fingerprint(harness: &AcpHarnessProfile) -> Vec<(String, String)> {
    let mut env = auth::load_saved_env(&harness.id);
    for (k, v) in &harness.launch.ephemeral_env {
        env.insert(k.clone(), v.clone());
    }
    env.into_iter().collect()
}

fn build_pool_key(
    harness: &AcpHarnessProfile,
    protocol: ProbeProtocol,
    args: &[String],
) -> ProbePoolKey {
    ProbePoolKey {
        harness_id: harness.id.clone(),
        protocol,
        binary: binary_fingerprint(&harness.command, &harness.launch.extra_path_dirs),
        args: args.to_vec(),
        env_fingerprint: env_fingerprint(harness),
    }
}

async fn spawn_and_init(spec: &ProbeSpec<'_>) -> Result<WarmProbeProcess, ProbeError> {
    let mut proc = spawn_probe_child(spec.harness, spec.args)?;
    let res = match spec.protocol {
        ProbeProtocol::AcpStdio => init_acp_stdio(&mut proc, spec.timeout).await,
        ProbeProtocol::ControlStream => init_control_stream(&mut proc, spec.timeout).await,
        ProbeProtocol::JsonRpcServer => init_jsonrpc_server(&mut proc, spec.timeout).await,
    };
    if let Err(err) = res {
        let _ = proc.child.kill().await;
        return Err(err);
    }
    Ok(proc)
}

fn spawn_probe_child(
    harness: &AcpHarnessProfile,
    args: &[String],
) -> Result<WarmProbeProcess, ProbeError> {
    let extra = &harness.launch.extra_path_dirs;
    let program = auth::resolve_binary_with(&harness.command, extra);
    let mut cmd = Command::new(&program);
    cmd.args(args)
        .env("PATH", auth::extended_path_with(extra))
        .env("NO_COLOR", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    auth::apply_saved_env(&mut cmd, &harness.id);
    cmd.envs(&harness.launch.ephemeral_env);
    let mut child = cmd
        .spawn()
        .map_err(|e| ProbeError::Transport(format!("failed to spawn `{}`: {e}", harness.command)))?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| ProbeError::Transport("probe child stdin unavailable".to_owned()))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| ProbeError::Transport("probe child stdout unavailable".to_owned()))?;
    let stderr_buf = Arc::new(Mutex::new(String::new()));
    if let Some(stderr) = child.stderr.take() {
        spawn_stderr_drain(stderr, Arc::clone(&stderr_buf));
    }
    Ok(WarmProbeProcess {
        child,
        stdin,
        lines: BufReader::new(stdout).lines(),
        stderr_buf,
        next_rpc_id: 1,
        last_used: Instant::now(),
        init_payload: None,
        init_observed_at: None,
        acp_session_id: None,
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

async fn init_acp_stdio(proc: &mut WarmProbeProcess, timeout: Duration) -> Result<(), ProbeError> {
    let init_id = proc.next_id();
    let init = json!({
        "jsonrpc": "2.0",
        "id": init_id,
        "method": "initialize",
        "params": acp_stdio::init_params(),
    });
    proc.write_line(&init).await?;
    let resp = proc
        .wait_matching(timeout, "ACP probe", |v| {
            v.get("id").and_then(Value::as_u64) == Some(init_id)
        })
        .await?;
    if let Some(err) = resp.get("error") {
        return Err(ProbeError::Application(format!("ACP initialize failed: {err}")));
    }
    proc.init_payload = Some(resp);
    proc.init_observed_at = Some(Instant::now());
    Ok(())
}

async fn init_control_stream(
    proc: &mut WarmProbeProcess,
    timeout: Duration,
) -> Result<(), ProbeError> {
    let req_id = format!("nacho-init-{}", proc.next_id());
    let init = json!({
        "type": "control_request",
        "request_id": req_id,
        "request": { "subtype": "initialize" },
    });
    proc.write_line(&init).await?;
    let resp = proc
        .wait_matching(timeout, "control probe", |v| {
            v.get("type").and_then(Value::as_str) == Some("control_response")
                && v.pointer("/response/request_id").and_then(Value::as_str)
                    == Some(req_id.as_str())
        })
        .await?;
    if resp.pointer("/response/subtype").and_then(Value::as_str) == Some("error") {
        let msg = resp
            .pointer("/response/error")
            .and_then(Value::as_str)
            .unwrap_or("control initialize failed");
        return Err(ProbeError::Application(msg.to_owned()));
    }
    proc.init_payload = Some(resp);
    proc.init_observed_at = Some(Instant::now());
    Ok(())
}

async fn init_jsonrpc_server(
    proc: &mut WarmProbeProcess,
    timeout: Duration,
) -> Result<(), ProbeError> {
    let init_id = proc.next_id();
    let init = json!({
        "jsonrpc": "2.0",
        "id": init_id,
        "method": "initialize",
        "params": { "clientInfo": { "name": "nacho-acp-proxy", "version": "0.1.0" } },
    });
    proc.write_line(&init).await?;
    let resp = proc
        .wait_matching(timeout, "JSON-RPC probe", |v| {
            v.get("id").and_then(Value::as_u64) == Some(init_id)
        })
        .await?;
    if let Some(err) = resp.get("error") {
        return Err(ProbeError::Application(format!("JSON-RPC initialize failed: {err}")));
    }
    let notif = json!({
        "jsonrpc": "2.0",
        "method": "notifications/initialized",
        "params": {},
    });
    proc.write_line(&notif).await?;
    proc.init_payload = Some(resp);
    proc.init_observed_at = Some(Instant::now());
    Ok(())
}

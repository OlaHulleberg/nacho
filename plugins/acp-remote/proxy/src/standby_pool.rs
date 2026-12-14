use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex as StdMutex, Weak};
use std::time::Duration;

use serde::Serialize;
use tokio::sync::{Mutex, RwLock, Semaphore};
use tokio::task::AbortHandle;
use tokio::time::Instant;

use crate::probe_pool::binary_fingerprint;
use crate::state::{WarmAcpProcess, WarmRpcProcess};

const DEFAULT_MAX_STANDBY_PROCS: usize = 8;
const STANDBY_SPAWN_CONCURRENCY: usize = 2;

pub(crate) type CommandLockMap = Arc<StdMutex<HashMap<String, Arc<RwLock<()>>>>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum StandbyProtocol {
    AcpStdio,
    JsonRpcThreadStream,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct StandbyKey {
    pub command: String,
    pub match_key: String,
}

#[derive(Clone)]
pub(crate) struct StandbyRpcMcp {
    pub server_name: String,
    pub listen_port: u16,
    pub internal_secret: String,
}

#[derive(Clone)]
pub(crate) struct StandbyLaunchSpec {
    pub key: StandbyKey,
    pub harness_id: String,
    pub protocol: StandbyProtocol,
    pub program: String,
    pub binary_path: String,
    pub binary_sig: (u128, u64),
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub env: BTreeMap<String, String>,
    pub removed_env: Vec<String>,
    pub session_match_key: String,
    pub handshake_timeout: Duration,
    pub rpc_mcp: Option<StandbyRpcMcp>,
}

pub(crate) struct StandbyKeyInput<'a> {
    pub protocol: StandbyProtocol,
    pub harness_id: &'a str,
    pub command: &'a str,
    pub extra_path_dirs: &'a [String],
    pub args: &'a [String],
    pub cwd: Option<&'a PathBuf>,
    pub env: &'a BTreeMap<String, String>,
    pub removed_env: &'a [String],
    pub ephemeral: bool,
    pub session_match_key: &'a str,
}

pub(crate) struct StandbySpecIdentity {
    pub key: StandbyKey,
    pub program: String,
    pub binary_path: String,
    pub binary_sig: (u128, u64),
}

#[derive(Serialize)]
struct StandbyMatchPayload<'a> {
    protocol: StandbyProtocol,
    harness_id: &'a str,
    binary_path: &'a str,
    binary_mtime_ns: u128,
    binary_size: u64,
    args: &'a [String],
    cwd: &'a str,
    env: &'a BTreeMap<String, String>,
    removed_env: &'a [String],
    ephemeral: bool,
    session_match_key: &'a str,
}

pub(crate) fn current_cwd() -> Option<PathBuf> {
    let cwd = std::env::current_dir().ok()?;
    Some(std::fs::canonicalize(&cwd).unwrap_or(cwd))
}

pub(crate) fn build_standby_identity(input: &StandbyKeyInput<'_>) -> StandbySpecIdentity {
    let program = crate::auth::resolve_binary_with(input.command, input.extra_path_dirs);
    let fp = binary_fingerprint(input.command, input.extra_path_dirs);
    let cwd_str = input
        .cwd
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let payload = StandbyMatchPayload {
        protocol: input.protocol,
        harness_id: input.harness_id,
        binary_path: &fp.resolved_path,
        binary_mtime_ns: fp.mtime_ns,
        binary_size: fp.size,
        args: input.args,
        cwd: &cwd_str,
        env: input.env,
        removed_env: input.removed_env,
        ephemeral: input.ephemeral,
        session_match_key: input.session_match_key,
    };
    let match_key = serde_json::to_string(&payload).unwrap_or_default();
    StandbySpecIdentity {
        key: StandbyKey {
            command: input.command.to_owned(),
            match_key,
        },
        program,
        binary_path: fp.resolved_path,
        binary_sig: (fp.mtime_ns, fp.size),
    }
}

pub(crate) enum StandbyProcess {
    Acp(WarmAcpProcess),
    Rpc(WarmRpcProcess),
}

impl StandbyProcess {
    fn is_alive(&mut self) -> bool {
        match self {
            Self::Acp(proc) => proc.is_alive(),
            Self::Rpc(proc) => proc.is_alive(),
        }
    }

    async fn kill_and_reap(self) {
        match self {
            Self::Acp(proc) => proc.kill_and_reap().await,
            Self::Rpc(proc) => proc.kill_and_reap().await,
        }
    }

    #[cfg(test)]
    fn pid(&self) -> Option<u32> {
        match self {
            Self::Acp(proc) => proc.child.id(),
            Self::Rpc(proc) => proc.child.id(),
        }
    }
}

struct StandbyEntry {
    proc: StandbyProcess,
    harness_id: String,
    binary_path: String,
    binary_sig: (u128, u64),
    created_at: Instant,
}

struct InFlightEntry {
    task_id: u64,
    harness_id: String,
    command: String,
    abort: AbortHandle,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct EpochSnapshot {
    global: u64,
    harness: u64,
    command: u64,
}

#[derive(Default)]
struct PoolState {
    closed: bool,
    global_epoch: u64,
    next_task_id: u64,
    harness_epochs: HashMap<String, u64>,
    command_epochs: HashMap<String, u64>,
    ready: HashMap<StandbyKey, StandbyEntry>,
    in_flight: HashMap<StandbyKey, InFlightEntry>,
}

impl PoolState {
    fn epochs_for(&self, harness_id: &str, command: &str) -> EpochSnapshot {
        EpochSnapshot {
            global: self.global_epoch,
            harness: self.harness_epochs.get(harness_id).copied().unwrap_or(0),
            command: self
                .command_epochs
                .get(command.trim())
                .copied()
                .unwrap_or(0),
        }
    }

    fn take_stale_binary_entries(
        &mut self,
        harness_id: &str,
        binary_path: &str,
        binary_sig: (u128, u64),
    ) -> Vec<StandbyEntry> {
        let keys: Vec<StandbyKey> = self
            .ready
            .iter()
            .filter(|(_, entry)| {
                entry.harness_id == harness_id
                    && entry.binary_path == binary_path
                    && entry.binary_sig != binary_sig
            })
            .map(|(k, _)| k.clone())
            .collect();
        keys.into_iter()
            .filter_map(|k| self.ready.remove(&k))
            .collect()
    }

    fn evict_excess(&mut self, keep_key: &StandbyKey) -> Vec<StandbyEntry> {
        let limit = max_standby_procs();
        let mut victims = Vec::new();
        while self.ready.len() > limit {
            let oldest = self
                .ready
                .iter()
                .filter(|(k, _)| *k != keep_key)
                .min_by_key(|(_, entry)| entry.created_at)
                .map(|(k, _)| k.clone());
            let Some(victim_key) = oldest else {
                break;
            };
            if let Some(entry) = self.ready.remove(&victim_key) {
                victims.push(entry);
            }
        }
        victims
    }

    fn finish_in_flight(&mut self, key: &StandbyKey, task_id: u64) {
        if self
            .in_flight
            .get(key)
            .is_some_and(|entry| entry.task_id == task_id)
        {
            self.in_flight.remove(key);
        }
    }
}

struct StandbyPoolInner {
    state: Mutex<PoolState>,
    spawn_sem: Arc<Semaphore>,
    command_locks: CommandLockMap,
}

impl StandbyPoolInner {
    fn is_command_write_locked(&self, command: &str) -> bool {
        let locks = self
            .command_locks
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        locks
            .get(command.trim())
            .is_some_and(|lock| lock.try_read().is_err())
    }
}

#[derive(Clone)]
pub(crate) struct StandbyPool {
    inner: Arc<StandbyPoolInner>,
}

impl StandbyPool {
    pub(crate) fn new(command_locks: CommandLockMap) -> Self {
        Self {
            inner: Arc::new(StandbyPoolInner {
                state: Mutex::new(PoolState::default()),
                spawn_sem: Arc::new(Semaphore::new(STANDBY_SPAWN_CONCURRENCY)),
                command_locks,
            }),
        }
    }

    pub(crate) async fn pop_acp(&self, key: &StandbyKey) -> Option<WarmAcpProcess> {
        match self.pop(key).await {
            Some(StandbyProcess::Acp(proc)) => Some(proc),
            Some(other) => {
                other.kill_and_reap().await;
                None
            }
            None => None,
        }
    }

    pub(crate) async fn pop_rpc(&self, key: &StandbyKey) -> Option<WarmRpcProcess> {
        match self.pop(key).await {
            Some(StandbyProcess::Rpc(proc)) => Some(proc),
            Some(other) => {
                other.kill_and_reap().await;
                None
            }
            None => None,
        }
    }

    async fn pop(&self, key: &StandbyKey) -> Option<StandbyProcess> {
        let entry = self.inner.state.lock().await.ready.remove(key)?;
        let mut proc = entry.proc;
        if proc.is_alive() {
            return Some(proc);
        }
        proc.kill_and_reap().await;
        None
    }

    pub(crate) async fn schedule_replenish(&self, spec: StandbyLaunchSpec) {
        if self.inner.is_command_write_locked(&spec.key.command) {
            return;
        }
        let stale = {
            let mut guard = self.inner.state.lock().await;
            if guard.closed {
                return;
            }
            let stale = guard.take_stale_binary_entries(
                &spec.harness_id,
                &spec.binary_path,
                spec.binary_sig,
            );
            if !guard.ready.contains_key(&spec.key) && !guard.in_flight.contains_key(&spec.key) {
                spawn_replenish_task(&self.inner, &mut guard, spec);
            }
            stale
        };
        kill_entries(stale).await;
    }

    pub(crate) async fn evict_harness(&self, harness_id: &str) {
        let victims = {
            let mut guard = self.inner.state.lock().await;
            let entry = guard
                .harness_epochs
                .entry(harness_id.to_owned())
                .or_insert(0);
            *entry = entry.wrapping_add(1);
            abort_in_flight_where(&mut guard, |e| e.harness_id == harness_id);
            remove_ready_where(&mut guard, |_, e| e.harness_id == harness_id)
        };
        kill_entries(victims).await;
    }

    pub(crate) async fn evict_command(&self, command: &str) {
        let trimmed = command.trim();
        let victims = {
            let mut guard = self.inner.state.lock().await;
            let entry = guard
                .command_epochs
                .entry(trimmed.to_owned())
                .or_insert(0);
            *entry = entry.wrapping_add(1);
            abort_in_flight_where(&mut guard, |e| e.command.trim() == trimmed);
            remove_ready_where(&mut guard, |k, _| k.command.trim() == trimmed)
        };
        kill_entries(victims).await;
    }

    pub(crate) async fn evict_all(&self) {
        let victims = {
            let mut guard = self.inner.state.lock().await;
            guard.global_epoch = guard.global_epoch.wrapping_add(1);
            abort_all_in_flight(&mut guard);
            guard.ready.drain().map(|(_, v)| v).collect::<Vec<_>>()
        };
        kill_entries(victims).await;
    }

    pub(crate) async fn shutdown(&self) {
        let victims = {
            let mut guard = self.inner.state.lock().await;
            guard.closed = true;
            guard.global_epoch = guard.global_epoch.wrapping_add(1);
            abort_all_in_flight(&mut guard);
            guard.ready.drain().map(|(_, v)| v).collect::<Vec<_>>()
        };
        kill_entries(victims).await;
    }

    pub(crate) async fn reap_idle(&self, max_idle: Duration) {
        let now = Instant::now();
        let victims = {
            let mut guard = self.inner.state.lock().await;
            let mut stale_keys = Vec::new();
            for (key, entry) in &mut guard.ready {
                if !entry.proc.is_alive()
                    || now.saturating_duration_since(entry.created_at) >= max_idle
                {
                    stale_keys.push(key.clone());
                }
            }
            stale_keys
                .into_iter()
                .filter_map(|k| guard.ready.remove(&k))
                .collect()
        };
        kill_entries(victims).await;
    }

    #[cfg(test)]
    pub(crate) async fn ready_count(&self) -> usize {
        self.inner.state.lock().await.ready.len()
    }

    #[cfg(test)]
    pub(crate) async fn in_flight_count(&self) -> usize {
        self.inner.state.lock().await.in_flight.len()
    }

    #[cfg(test)]
    pub(crate) async fn ready_pid(&self, key: &StandbyKey) -> Option<u32> {
        self.inner
            .state
            .lock()
            .await
            .ready
            .get(key)
            .and_then(|e| e.proc.pid())
    }

    #[cfg(test)]
    pub(crate) async fn ready_pid_for_harness(&self, harness_id: &str) -> Option<u32> {
        self.inner
            .state
            .lock()
            .await
            .ready
            .values()
            .find(|e| e.harness_id == harness_id)
            .and_then(|e| e.proc.pid())
    }

    #[cfg(test)]
    pub(crate) async fn wait_ready(&self, key: &StandbyKey, timeout: Duration) -> Option<u32> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(pid) = self.ready_pid(key).await {
                return Some(pid);
            }
            if Instant::now() >= deadline {
                return None;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    }

    #[cfg(test)]
    pub(crate) async fn insert_ready_for_test(
        &self,
        spec: &StandbyLaunchSpec,
        proc: StandbyProcess,
    ) {
        let entry = StandbyEntry {
            proc,
            harness_id: spec.harness_id.clone(),
            binary_path: spec.binary_path.clone(),
            binary_sig: spec.binary_sig,
            created_at: Instant::now(),
        };
        let old = self
            .inner
            .state
            .lock()
            .await
            .ready
            .insert(spec.key.clone(), entry);
        if let Some(prev) = old {
            prev.proc.kill_and_reap().await;
        }
    }
}

fn spawn_replenish_task(
    inner: &Arc<StandbyPoolInner>,
    guard: &mut PoolState,
    spec: StandbyLaunchSpec,
) {
    let epochs = guard.epochs_for(&spec.harness_id, &spec.key.command);
    let task_id = guard.next_task_id;
    guard.next_task_id = guard.next_task_id.wrapping_add(1);
    let key = spec.key.clone();
    let harness_id = spec.harness_id.clone();
    let command = spec.key.command.clone();
    let weak = Arc::downgrade(inner);
    let handle = tokio::spawn(async move {
        run_replenish(weak, spec, epochs, task_id).await;
    });
    guard.in_flight.insert(
        key,
        InFlightEntry {
            task_id,
            harness_id,
            command,
            abort: handle.abort_handle(),
        },
    );
}

async fn run_replenish(
    weak: Weak<StandbyPoolInner>,
    spec: StandbyLaunchSpec,
    epochs: EpochSnapshot,
    task_id: u64,
) {
    let Some(inner) = weak.upgrade() else {
        return;
    };
    let Ok(_permit) = inner.spawn_sem.clone().acquire_owned().await else {
        clear_in_flight(&weak, &spec.key, task_id).await;
        return;
    };
    if is_stale_before_spawn(&inner, &spec, epochs).await {
        clear_in_flight(&weak, &spec.key, task_id).await;
        return;
    }
    drop(inner);
    let Ok(proc) = spawn_and_init_standby(&spec).await else {
        clear_in_flight(&weak, &spec.key, task_id).await;
        return;
    };
    store_replenished(weak, spec, epochs, task_id, proc).await;
}

async fn is_stale_before_spawn(
    inner: &StandbyPoolInner,
    spec: &StandbyLaunchSpec,
    epochs: EpochSnapshot,
) -> bool {
    if inner.is_command_write_locked(&spec.key.command) {
        return true;
    }
    let guard = inner.state.lock().await;
    guard.closed || guard.epochs_for(&spec.harness_id, &spec.key.command) != epochs
}

async fn clear_in_flight(weak: &Weak<StandbyPoolInner>, key: &StandbyKey, task_id: u64) {
    if let Some(inner) = weak.upgrade() {
        inner.state.lock().await.finish_in_flight(key, task_id);
    }
}

async fn store_replenished(
    weak: Weak<StandbyPoolInner>,
    spec: StandbyLaunchSpec,
    epochs: EpochSnapshot,
    task_id: u64,
    mut proc: StandbyProcess,
) {
    let Some(inner) = weak.upgrade() else {
        proc.kill_and_reap().await;
        return;
    };
    let (rejected, victims) = {
        let mut guard = inner.state.lock().await;
        guard.finish_in_flight(&spec.key, task_id);
        let stale = guard.closed
            || guard.epochs_for(&spec.harness_id, &spec.key.command) != epochs
            || inner.is_command_write_locked(&spec.key.command)
            || !proc.is_alive();
        if stale {
            (Some(proc), Vec::new())
        } else {
            let entry = StandbyEntry {
                proc,
                harness_id: spec.harness_id,
                binary_path: spec.binary_path,
                binary_sig: spec.binary_sig,
                created_at: Instant::now(),
            };
            let mut victims = Vec::new();
            if let Some(prev) = guard.ready.insert(spec.key.clone(), entry) {
                victims.push(prev);
            }
            victims.extend(guard.evict_excess(&spec.key));
            (None, victims)
        }
    };
    if let Some(proc) = rejected {
        proc.kill_and_reap().await;
    }
    kill_entries(victims).await;
}

async fn spawn_and_init_standby(spec: &StandbyLaunchSpec) -> Result<StandbyProcess, String> {
    match spec.protocol {
        StandbyProtocol::AcpStdio => crate::acp_stdio::spawn_and_init_standby(spec)
            .await
            .map(StandbyProcess::Acp),
        StandbyProtocol::JsonRpcThreadStream => crate::thread_rpc::spawn_and_init_standby(spec)
            .await
            .map(StandbyProcess::Rpc),
    }
}

fn abort_in_flight_where(guard: &mut PoolState, pred: impl Fn(&InFlightEntry) -> bool) {
    let keys: Vec<StandbyKey> = guard
        .in_flight
        .iter()
        .filter(|(_, e)| pred(e))
        .map(|(k, _)| k.clone())
        .collect();
    for key in keys {
        if let Some(entry) = guard.in_flight.remove(&key) {
            entry.abort.abort();
        }
    }
}

fn abort_all_in_flight(guard: &mut PoolState) {
    for (_, entry) in guard.in_flight.drain() {
        entry.abort.abort();
    }
}

fn remove_ready_where(
    guard: &mut PoolState,
    pred: impl Fn(&StandbyKey, &StandbyEntry) -> bool,
) -> Vec<StandbyEntry> {
    let keys: Vec<StandbyKey> = guard
        .ready
        .iter()
        .filter(|(k, e)| pred(k, e))
        .map(|(k, _)| k.clone())
        .collect();
    keys.into_iter()
        .filter_map(|k| guard.ready.remove(&k))
        .collect()
}

async fn kill_entries(entries: Vec<StandbyEntry>) {
    for entry in entries {
        entry.proc.kill_and_reap().await;
    }
}

fn max_standby_procs() -> usize {
    std::env::var("NACHO_ACP_MAX_STANDBY_PROCS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|&n| n >= 1)
        .unwrap_or(DEFAULT_MAX_STANDBY_PROCS)
}

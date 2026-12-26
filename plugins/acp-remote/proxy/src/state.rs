use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant, SystemTime};

use nacho_contracts::acp_remote::{AcpMcpBinding, AcpProxyTurnReq};
use nacho_contracts::agent::ExternalSteerReq;
use tokio::time::Instant as SteerInstant;
use tokio::process::{Child, ChildStdin};
use tokio::sync::{Mutex, RwLock, Semaphore, oneshot};

use crate::auth::AuthAttemptRecord;
use crate::command_jobs::{CommandJobs, MCP_FOREGROUND_CUTOFF, MCP_BACKGROUND_TIMEOUT};
use crate::integrations::WarmIntegrationDaemon;
use crate::probe_cache::ProbeCache;
use crate::probe_pool::ProbePool;
use crate::readiness::CommandAccess;
use crate::standby_pool::StandbyPool;

const COLD_SPAWN_CONCURRENCY: usize = 2;
const MIN_DAEMON_IDLE_SECS: u64 = 360;

pub(crate) struct WarmAcpProcess {
    pub projection: Box<crate::vibe_events::Session>,
    pub children: Box<crate::acp_events::SessionTree>,
    pub supports_audio: bool,
    pub command: String,
    pub match_key: String,
    pub child: Child,
    pub stdin: ChildStdin,
    pub reader: crate::inbox::Inbox,
    pub stderr_buf: Arc<Mutex<String>>,
    pub stderr_task: Option<tokio::task::JoinHandle<()>>,
    pub next_rpc_id: u64,
    pub open_session_id: Option<String>,
    pub supports_steering: bool,
    pub applied_mode: Option<String>,
    pub applied_model: Option<String>,
    pub applied_effort: Option<String>,
    pub config_options: Vec<serde_json::Value>,
}

impl WarmAcpProcess {
    pub(crate) fn matches(&self, command: &str, match_key: &str) -> bool {
        self.command == command && self.match_key == match_key
    }

    pub(crate) fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    pub(crate) fn next_id(&mut self) -> u64 {
        let id = self.next_rpc_id;
        self.next_rpc_id += 1;
        id
    }

    pub(crate) async fn kill_and_reap(mut self) {
        let _ = self.child.kill().await;
        if let Some(task) = self.stderr_task.take() {
            task.abort();
        }
    }
}

impl Drop for WarmAcpProcess {
    fn drop(&mut self) {
        if let Some(task) = self.stderr_task.take() {
            task.abort();
        }
    }
}

pub(crate) struct WarmCliProcess {
    pub session: Option<String>,
    pub command: String,
    pub match_key: String,
    pub child: Child,
    pub stdin: ChildStdin,
    pub reader: crate::inbox::Inbox,
    pub temp_files: Vec<PathBuf>,
}

impl WarmCliProcess {
    pub(crate) fn matches(&self, command: &str, match_key: &str) -> bool {
        self.command == command && self.match_key == match_key
    }

    pub(crate) fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }
}

impl Drop for WarmCliProcess {
    fn drop(&mut self) {
        for path in &self.temp_files {
            let _ = std::fs::remove_file(path);
        }
    }
}

pub(crate) struct WarmRpcProcess {
    pub command: String,
    pub match_key: String,
    pub child: Child,
    pub stdin: ChildStdin,
    pub reader: crate::inbox::Inbox,
    pub next_rpc_id: u64,
    pub open_thread_id: Option<String>,
    pub temp_files: Vec<PathBuf>,
    pub mcp_route_id: Option<String>,
}

impl WarmRpcProcess {
    pub(crate) fn matches(&self, command: &str, match_key: &str) -> bool {
        self.command == command && self.match_key == match_key
    }

    pub(crate) fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    pub(crate) fn next_id(&mut self) -> u64 {
        let id = self.next_rpc_id;
        self.next_rpc_id += 1;
        id
    }

    pub(crate) async fn kill_and_reap(mut self) {
        let _ = self.child.kill().await;
    }
}

impl Drop for WarmRpcProcess {
    fn drop(&mut self) {
        for path in &self.temp_files {
            let _ = std::fs::remove_file(path);
        }
    }
}

const DEFAULT_MAX_WARM_PROCS: usize = 3;

fn max_warm_procs() -> usize {
    std::env::var("NACHO_ACP_MAX_WARM_PROCS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|&n| n >= 1)
        .unwrap_or(DEFAULT_MAX_WARM_PROCS)
}

impl SessionRecord {
    fn reap_steers(&mut self) {
        self.early.retain(|(at, _)| at.elapsed() < STEER_TTL);
    }

    fn steer(&mut self, req: ExternalSteerReq) -> bool {
        if let Some(active) = self.active_turn.as_mut() {
            return active.admit(req);
        }
        if req.answers.is_some() || self.last_turn.is_some_and(|id| req.turn_id <= id) {
            return false;
        }
        self.reap_steers();
        if self.early.iter().any(|(_, old)| old.turn_id == req.turn_id && old.id == req.id) {
            return true;
        }
        if self.early.len() >= STEER_CAPACITY {
            return false;
        }
        self.last_activity = Instant::now();
        self.early.push_back((SteerInstant::now(), req));
        true
    }

    fn has_warm(&self) -> bool {
        self.warm_acp.is_some() || self.warm_cli.is_some() || self.warm_rpc.is_some()
    }

    fn clear_warm(&mut self) {
        self.warm_acp = None;
        self.warm_cli = None;
        self.warm_rpc = None;
    }
}

fn evict_excess_warm(sessions: &mut HashMap<String, SessionRecord>, keep_session: &str) {
    let limit = max_warm_procs();
    loop {
        let count = sessions.values().filter(|rec| rec.has_warm()).count();
        if count <= limit {
            break;
        }
        let oldest = sessions
            .iter()
            .filter(|(id, rec)| id.as_str() != keep_session && rec.active_turn.is_none() && rec.has_warm())
            .min_by_key(|(_, rec)| rec.last_activity)
            .map(|(id, _)| id.clone());
        let Some(victim) = oldest else {
            break;
        };
        if let Some(rec) = sessions.get_mut(&victim) {
            rec.clear_warm();
        }
    }
}

pub(crate) struct ActiveTurn {
    pub turn_id: u64,
    pub in_flight_mcp: Arc<std::sync::atomic::AtomicUsize>,
    pub mcp_idle: Arc<tokio::sync::Notify>,
    pub pause_armed: Arc<std::sync::atomic::AtomicBool>,
    pub pause_tx: Option<oneshot::Sender<crate::pause::PauseReq>>,
    pub cancel_tx: Option<oneshot::Sender<()>>,
    steering: crate::steering::Sender,
    questions: crate::thread_rpc::PendingQuestions,
    admitted: HashSet<String>,
    inbox: Option<crate::steering::Inbox>,
}

const MAX_SESSIONS_FOR_EARLY_STEER: usize = 256;
const STEER_CAPACITY: usize = 16;
const STEER_TTL: Duration = Duration::from_secs(10);

impl ActiveTurn {
    fn admit(&mut self, req: ExternalSteerReq) -> bool {
        if self.turn_id != req.turn_id || self.cancel_tx.is_none() {
            return false;
        }
        if let Some(answers) = &req.answers
            && !self.questions.accepts(&req.id, answers)
        {
            return false;
        }
        if self.admitted.contains(&req.id) {
            return true;
        }
        let id = req.id.clone();
        if self.steering.try_send(req).is_err() {
            return false;
        }
        self.admitted.insert(id);
        true
    }
}

pub(crate) struct SessionRecord {
    early: VecDeque<(SteerInstant, ExternalSteerReq)>,
    last_turn: Option<u64>,
    pub external_session_id: Option<String>,
    pub idle_timeout: Duration,
    pub last_activity: Instant,
    pub active_turn: Option<ActiveTurn>,
    pub active_mcp: Option<AcpMcpBinding>,
    pub warm_acp: Option<WarmAcpProcess>,
    pub warm_cli: Option<WarmCliProcess>,
    pub warm_rpc: Option<WarmRpcProcess>,
}

#[derive(Clone)]
pub(crate) struct McpRouteEntry {
    pub binding: AcpMcpBinding,
    pub logical_session_id: String,
}

pub(crate) type McpContext = McpRouteEntry;

pub(crate) struct McpRouteGuard {
    routes: Arc<StdMutex<HashMap<String, McpRouteEntry>>>,
    route_id: String,
}

impl Drop for McpRouteGuard {
    fn drop(&mut self) {
        let mut map = self.routes.lock().unwrap_or_else(|err| err.into_inner());
        map.remove(&self.route_id);
    }
}

#[derive(Clone)]
pub(crate) struct ProxyState {
    pub token: Option<String>,
    pub idle_timeout: Duration,
    pub daemon_idle_timeout: Duration,
    pub exit_on_idle: bool,
    pub listen_port: Arc<Mutex<u16>>,
    pub internal_secret: String,
    pub instance_generation: String,
    pub operations: crate::operations::Operations,
    pub admission: Arc<tokio::sync::RwLock<()>>,
    pub command_jobs: CommandJobs,
    pub mcp_foreground_cutoff: Duration,
    pub mcp_client: reqwest::Client,
    pub http_client: reqwest::Client,
    pub sessions: Arc<Mutex<HashMap<String, SessionRecord>>>,
    pub auth_attempts: Arc<Mutex<HashMap<String, Arc<Mutex<AuthAttemptRecord>>>>>,
    pub integration_daemons: Arc<Mutex<HashMap<String, WarmIntegrationDaemon>>>,
    pub probe_pool: ProbePool,
    pub probe_cache: ProbeCache,
    pub upgrade_failures: Arc<crate::readiness::UpgradeFailures>,
    pub standby_procs: StandbyPool,
    pub cold_spawn_sem: Arc<Semaphore>,
    command_locks: Arc<StdMutex<HashMap<String, Arc<RwLock<()>>>>>,
    mcp_routes: Arc<StdMutex<HashMap<String, McpRouteEntry>>>,
    pub drain_task: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>,
    pub last_global_activity: Arc<Mutex<Instant>>,
}

impl ProxyState {
    pub(crate) fn try_new(
        token: Option<String>,
        idle_timeout_secs: u64,
        exit_on_idle: bool,
    ) -> Result<Self, String> {
        let token = token.filter(|t| !t.trim().is_empty());
        let idle_timeout = Duration::from_secs(idle_timeout_secs.max(60));
        let daemon_idle_timeout = if exit_on_idle {
            idle_timeout
        } else {
            idle_timeout.max(Duration::from_secs(MIN_DAEMON_IDLE_SECS))
        };
        let cold_spawn_sem = Arc::new(Semaphore::new(COLD_SPAWN_CONCURRENCY));
        let command_locks: Arc<StdMutex<HashMap<String, Arc<RwLock<()>>>>> = Arc::default();
        let client = |timeout| {
            reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(15))
                .timeout(timeout)
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(|err| err.to_string())
        };
        Ok(Self {
            token,
            idle_timeout,
            daemon_idle_timeout,
            exit_on_idle,
            listen_port: Arc::new(Mutex::new(7430)),
            internal_secret: random_hex_secret()?,
            instance_generation: random_hex_secret()?,
            operations: Default::default(),
            admission: Arc::default(),
            http_client: client(MCP_FOREGROUND_CUTOFF)?,
            mcp_client: client(MCP_BACKGROUND_TIMEOUT)?,
            command_jobs: CommandJobs::default(),
            mcp_foreground_cutoff: MCP_FOREGROUND_CUTOFF,
            sessions: Arc::new(Mutex::new(HashMap::new())),
            auth_attempts: Arc::new(Mutex::new(HashMap::new())),
            integration_daemons: Arc::new(Mutex::new(HashMap::new())),
            probe_pool: ProbePool::new(Arc::clone(&cold_spawn_sem)),
            probe_cache: ProbeCache::default(),
            upgrade_failures: Arc::default(),
            standby_procs: StandbyPool::new(Arc::clone(&command_locks)),
            cold_spawn_sem,
            command_locks,
            mcp_routes: Arc::default(),
            drain_task: Arc::default(),
            last_global_activity: Arc::new(Mutex::new(Instant::now())),
        })
    }

    #[cfg(test)]
    pub(crate) fn with_mcp_foreground_cutoff(mut self, cutoff: Duration) -> Self {
        self.mcp_foreground_cutoff = cutoff;
        self
    }

    pub(crate) async fn set_listen_port(&self, port: u16) {
        *self.listen_port.lock().await = port;
    }

    pub(crate) async fn listen_port(&self) -> u16 {
        *self.listen_port.lock().await
    }

    pub(crate) async fn loopback_mcp(
        &self,
        session_id: &str,
        mcp: Option<&AcpMcpBinding>,
    ) -> Option<AcpMcpBinding> {
        let mcp = mcp?;
        let port = self.listen_port().await;
        Some(AcpMcpBinding {
            server_name: mcp.server_name.clone(),
            url: format!("http://localhost:{port}/internal/mcp/{session_id}"),
            token: self.internal_secret.clone(),
        })
    }

    pub(crate) fn bind_mcp_route(
        &self,
        route_id: &str,
        session_id: &str,
        mcp: AcpMcpBinding,
    ) -> McpRouteGuard {
        let mut map = self
            .mcp_routes
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        map.insert(route_id.to_owned(), McpRouteEntry {
            binding: mcp,
            logical_session_id: session_id.to_owned(),
        });
        McpRouteGuard {
            routes: Arc::clone(&self.mcp_routes),
            route_id: route_id.to_owned(),
        }
    }

    pub(crate) async fn mcp_context(&self, session_id: &str) -> Option<McpContext> {
        if let Some(mcp) = self
            .sessions
            .lock()
            .await
            .get(session_id)
            .and_then(|s| s.active_mcp.clone())
        {
            return Some(McpContext {
                binding: mcp,
                logical_session_id: session_id.to_owned(),
            });
        }
        self.mcp_routes
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .get(session_id)
            .cloned()
    }

    pub(crate) async fn touch_global(&self) {
        *self.last_global_activity.lock().await = Instant::now();
    }

    pub(crate) async fn active_count(&self) -> usize {
        self.sessions.lock().await.len()
    }

    pub(crate) async fn external_id(&self, session_id: &str) -> Option<String> {
        self.sessions
            .lock()
            .await
            .get(session_id)
            .and_then(|s| s.external_session_id.clone())
    }

    pub(crate) async fn set_external_id(&self, session_id: &str, ext_id: String) {
        let mut guard = self.sessions.lock().await;
        let entry = guard
            .entry(session_id.to_owned())
            .or_insert_with(|| new_record(self.idle_timeout));
        entry.external_session_id = Some(ext_id);
        entry.last_activity = Instant::now();
    }

    pub(crate) async fn clear_external_id(&self, session_id: &str) {
        let mut guard = self.sessions.lock().await;
        if let Some(entry) = guard.get_mut(session_id) {
            entry.external_session_id = None;
            entry.last_activity = Instant::now();
        }
    }

    pub(crate) async fn take_warm_acp(&self, session_id: &str) -> Option<WarmAcpProcess> {
        let mut guard = self.sessions.lock().await;
        guard.get_mut(session_id).and_then(|r| r.warm_acp.take())
    }

    pub(crate) async fn put_warm_acp(&self, session_id: &str, mut proc: WarmAcpProcess) {
        let mut guard = self.sessions.lock().await;
        if let Some(entry) = guard.get_mut(session_id) {
            proc.reader.park();
            entry.warm_acp = Some(proc);
            entry.last_activity = Instant::now();
            evict_excess_warm(&mut guard, session_id);
        }
    }

    pub(crate) async fn take_warm_cli(&self, session_id: &str) -> Option<WarmCliProcess> {
        let mut guard = self.sessions.lock().await;
        guard.get_mut(session_id).and_then(|r| r.warm_cli.take())
    }

    pub(crate) async fn put_warm_cli(&self, session_id: &str, mut proc: WarmCliProcess) {
        let mut guard = self.sessions.lock().await;
        if let Some(entry) = guard.get_mut(session_id) {
            proc.reader.park();
            entry.warm_cli = Some(proc);
            entry.last_activity = Instant::now();
            evict_excess_warm(&mut guard, session_id);
        }
    }

    pub(crate) async fn take_warm_rpc(&self, session_id: &str) -> Option<WarmRpcProcess> {
        let mut guard = self.sessions.lock().await;
        guard.get_mut(session_id).and_then(|r| r.warm_rpc.take())
    }

    pub(crate) async fn put_warm_rpc(&self, session_id: &str, mut proc: WarmRpcProcess) {
        let mut guard = self.sessions.lock().await;
        if let Some(entry) = guard.get_mut(session_id) {
            proc.reader.park();
            entry.warm_rpc = Some(proc);
            entry.last_activity = Instant::now();
            evict_excess_warm(&mut guard, session_id);
        }
    }

    pub(crate) fn command_lock(&self, command: &str) -> Arc<RwLock<()>> {
        let mut locks = self
            .command_locks
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        locks.retain(|_, lock| Arc::strong_count(lock) > 1);
        locks.entry(command.trim().to_owned()).or_default().clone()
    }

    pub(crate) async fn register_turn(
        &self,
        req: &AcpProxyTurnReq,
        cancel_tx: oneshot::Sender<()>,
    ) -> (CommandAccess, crate::pause::Boundary) {
        let access = CommandAccess::acquire(self, &req.harness, false).await;
        let mut guard = self.sessions.lock().await;
        let session_idle = Duration::from_secs(req.idle_timeout_secs.max(60)).min(self.idle_timeout);
        let entry = guard
            .entry(req.session_id.clone())
            .or_insert_with(|| new_record(session_idle));
        entry.idle_timeout = session_idle;
        if req.fresh {
            entry.external_session_id = None;
            entry.warm_acp = None;
            entry.warm_cli = None;
            entry.warm_rpc = None;
        }
        entry.last_activity = Instant::now();
        entry.active_mcp = req.mcp.clone();
        let (steering, inbox) = tokio::sync::mpsc::channel(STEER_CAPACITY);
        let mut active = ActiveTurn {
            turn_id: req.turn_id,
            cancel_tx: Some(cancel_tx),
            in_flight_mcp: Default::default(),
            mcp_idle: Default::default(),
            pause_armed: Default::default(),
            pause_tx: None,
            steering,
            admitted: HashSet::new(),
            questions: Default::default(),
            inbox: Some(inbox),
        };
        entry.reap_steers();
        for (_, input) in entry.early.drain(..) {
            active.admit(input);
        }
        entry.last_turn = Some(req.turn_id);
        let boundary = crate::pause::Boundary::new(&mut active);
        entry.active_turn = Some(active);
        (access, boundary)
    }

    pub(crate) async fn evict_warm_for_harness(&self, harness_id: &str) {
        self.probe_pool.evict_harness(harness_id).await;
        self.probe_cache.evict_harness(harness_id).await;
        self.standby_procs.evict_harness(harness_id).await;
    }

    pub(crate) async fn evict_all_for_upgrade(&self, harness_id: &str, command: &str) {
        self.evict_warm_for_harness(harness_id).await;
        self.standby_procs.evict_command(command).await;
        let victims = self.take_session_warm_for_command(command).await;
        for victim in victims {
            victim.kill().await;
        }
        if let Some(mut daemon) = self.integration_daemons.lock().await.remove(harness_id) {
            let _ = daemon.child.kill().await;
        }
    }

    pub(crate) async fn shutdown(&self) {
        self.standby_procs.shutdown().await;
    }

    async fn take_session_warm_for_command(&self, command: &str) -> Vec<WarmVictim> {
        let mut victims = Vec::new();
        let mut guard = self.sessions.lock().await;
        for rec in guard.values_mut() {
            if rec.warm_acp.as_ref().is_some_and(|p| p.command == command)
                && let Some(p) = rec.warm_acp.take()
            {
                victims.push(WarmVictim::Acp(p));
            }
            if rec.warm_cli.as_ref().is_some_and(|p| p.command == command)
                && let Some(p) = rec.warm_cli.take()
            {
                victims.push(WarmVictim::Cli(p));
            }
            if rec.warm_rpc.as_ref().is_some_and(|p| p.command == command)
                && let Some(p) = rec.warm_rpc.take()
            {
                victims.push(WarmVictim::Rpc(p));
            }
        }
        victims
    }

    pub(crate) async fn clear_turn(&self, req: &AcpProxyTurnReq) {
        let mut guard = self.sessions.lock().await;
        if let Some(entry) = guard.get_mut(&req.session_id)
            && entry
                .active_turn
                .as_ref()
                .is_some_and(|turn| turn.turn_id == req.turn_id)
        {
            entry.active_turn = None;
            entry.active_mcp = None;
            entry.last_activity = Instant::now();
        }
    }

    pub(crate) async fn take_inbox(&self, req: &AcpProxyTurnReq) -> Option<crate::steering::Inbox> {
        let mut sessions = self.sessions.lock().await;
        let turn = sessions.get_mut(&req.session_id)?.active_turn.as_mut()?;
        if turn.turn_id != req.turn_id || req.ephemeral {
            return None;
        }
        turn.inbox.take()
    }

    pub(crate) async fn questions(
        &self,
        req: &AcpProxyTurnReq,
    ) -> Option<crate::thread_rpc::PendingQuestions> {
        let sessions = self.sessions.lock().await;
        let turn = sessions.get(&req.session_id)?.active_turn.as_ref()?;
        (req.question_mode == nacho_contracts::acp_remote::AcpQuestionMode::Interactive
            && !req.ephemeral
            && turn.turn_id == req.turn_id)
            .then(|| turn.questions.clone())
    }

    pub(crate) async fn steer(&self, req: ExternalSteerReq) -> bool {
        let mut sessions = self.sessions.lock().await;
        let entry = match sessions.get_mut(&req.session_id) {
            Some(entry) => entry,
            None => {
                if req.answers.is_some() || sessions.len() >= MAX_SESSIONS_FOR_EARLY_STEER {
                    return false;
                }
                sessions.entry(req.session_id.clone()).or_insert_with(|| new_record(STEER_TTL))
            }
        };
        entry.steer(req)
    }

    pub(crate) async fn cancel_session(&self, session_id: &str, turn_id: Option<u64>) -> bool {
        let mut guard = self.sessions.lock().await;
        if let Some(entry) = guard.get_mut(session_id)
            && let Some(active) = entry.active_turn.as_mut()
            && turn_id.is_none_or(|id| id == active.turn_id)
            && let Some(tx) = active.cancel_tx.take()
        {
            let _ = tx.send(());
            return true;
        }
        false
    }

    pub(crate) async fn stop_session(&self, session_id: &str) -> Option<SessionRecord> {
        let mut guard = self.sessions.lock().await;
        self.command_jobs.remove_session(session_id);
        let mut entry = guard.remove(session_id)?;
        entry.early.clear();
        if let Some(active) = entry.active_turn.as_mut()
            && let Some(tx) = active.cancel_tx.take()
        {
            let _ = tx.send(());
        }
        Some(entry)
    }

    pub(crate) async fn insert_auth_attempt(
        &self,
        id: String,
        record: Arc<Mutex<AuthAttemptRecord>>,
    ) {
        self.auth_attempts.lock().await.insert(id, record);
    }

    pub(crate) async fn get_auth_attempt(&self, id: &str) -> Option<Arc<Mutex<AuthAttemptRecord>>> {
        self.auth_attempts.lock().await.get(id).cloned()
    }

    pub(crate) async fn remove_auth_attempt(
        &self,
        id: &str,
    ) -> Option<Arc<Mutex<AuthAttemptRecord>>> {
        self.auth_attempts.lock().await.remove(id)
    }

    pub(crate) async fn reap_idle(&self) -> bool {
        let now = Instant::now();
        self.command_jobs.reap(now);
        let mut guard = self.sessions.lock().await;
        guard.retain(|_, rec| {
            rec.reap_steers();
            rec.active_turn.is_some() || now.duration_since(rec.last_activity) < rec.idle_timeout
        });
        let empty = guard.is_empty();
        drop(guard);
        let auth_busy = self.reap_expired_auth_attempts(now).await;
        {
            let mut daemons = self.integration_daemons.lock().await;
            daemons.retain(|_, daemon| {
                daemon.is_alive() && now.duration_since(daemon.last_used) < self.daemon_idle_timeout
            });
        }
        self.probe_pool.reap_idle(self.daemon_idle_timeout).await;
        self.standby_procs.reap_idle(self.daemon_idle_timeout).await;
        sweep_stale_temp_files(self.idle_timeout);
        if self.exit_on_idle && empty && !auth_busy && !self.commands_busy()
            && !self.command_jobs.has_running()
        {
            let last = *self.last_global_activity.lock().await;
            return now.duration_since(last) >= self.idle_timeout;
        }
        false
    }

    pub(crate) async fn busy(&self) -> bool {
        self.sessions.lock().await.values().any(|rec| rec.active_turn.is_some())
            || self.reap_expired_auth_attempts(Instant::now()).await
            || self.commands_busy()
            || self.command_jobs.has_running()
    }

    fn commands_busy(&self) -> bool {
        self.command_locks
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .values()
            .any(|lock| lock.try_write().is_err())
    }

    async fn reap_expired_auth_attempts(&self, now: Instant) -> bool {
        let attempts: Vec<(String, Arc<Mutex<AuthAttemptRecord>>)> = self
            .auth_attempts
            .lock()
            .await
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let mut expired_ids = Vec::new();
        let mut active_pending = false;
        for (id, rec) in attempts {
            crate::auth::refresh_attempt_exit(&rec).await;
            let guard = rec.lock().await;
            if now >= guard.expires_at {
                expired_ids.push(id);
            } else if guard.snapshot.state == nacho_contracts::acp_remote::AcpAuthState::Pending {
                active_pending = true;
            }
        }
        if !expired_ids.is_empty() {
            let mut map = self.auth_attempts.lock().await;
            for id in expired_ids {
                map.remove(&id);
            }
        }
        active_pending
    }
}

enum WarmVictim {
    Acp(WarmAcpProcess),
    Cli(WarmCliProcess),
    Rpc(WarmRpcProcess),
}

impl WarmVictim {
    async fn kill(self) {
        match self {
            Self::Acp(p) => p.kill_and_reap().await,
            Self::Cli(mut p) => {
                let _ = p.child.kill().await;
            }
            Self::Rpc(p) => p.kill_and_reap().await,
        }
    }
}

fn new_record(idle_timeout: Duration) -> SessionRecord {
    SessionRecord {
        external_session_id: None,
        idle_timeout,
        last_activity: Instant::now(),
        early: Default::default(),
        last_turn: None,
        active_turn: None,
        active_mcp: None,
        warm_acp: None,
        warm_cli: None,
        warm_rpc: None,
    }
}

pub(crate) fn random_hex_secret() -> Result<String, String> {
    let mut bytes = [0_u8; 24];
    getrandom::fill(&mut bytes).map_err(|err| format!("failed generating internal secret: {err}"))?;
    let mut out = String::with_capacity(48);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    Ok(out)
}

pub(crate) fn sweep_stale_temp_files(max_age: Duration) {
    let cutoff = SystemTime::now().checked_sub(max_age);
    let Ok(entries) = std::fs::read_dir(std::env::temp_dir()) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !name_str.starts_with("nacho-mcp-") && !name_str.starts_with("nacho-img-") {
            continue;
        }
        let is_old = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .is_some_and(|mtime| cutoff.is_some_and(|c| mtime < c));
        if is_old {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

pub(crate) fn detect_harnesses(bins: Option<&str>) -> Vec<String> {
    let Some(raw) = bins else {
        return Vec::new();
    };
    raw.split(',')
        .map(str::trim)
        .filter(|bin| is_safe_bin_name(bin) && command_in_path(bin))
        .map(str::to_owned)
        .collect()
}

fn is_safe_bin_name(bin: &str) -> bool {
    !bin.is_empty()
        && bin
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

pub(crate) fn render_template(
    input: &str,
    mcp: Option<&nacho_contracts::acp_remote::AcpMcpBinding>,
) -> String {
    let (server, url, token) = match mcp {
        Some(binding) => (
            binding.server_name.as_str(),
            binding.url.as_str(),
            binding.token.as_str(),
        ),
        None => ("nacho", "", ""),
    };
    input
        .replace("{mcp_server}", server)
        .replace("{mcp_url}", url)
        .replace("{mcp_token}", token)
}

pub(crate) fn command_in_path(bin: &str) -> bool {
    let extra = vec![format!("~/.{bin}/bin")];
    let path_var = crate::auth::extended_path_with(&extra);
    std::env::split_paths(&path_var).any(|dir| dir.join(bin).is_file())
}

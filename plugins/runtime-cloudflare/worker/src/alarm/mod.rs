use std::future::Future;
use std::pin::Pin;

use nacho_contracts::timer::ScheduleTimerReq;
use nacho_kernel::KernelError;

#[cfg(target_arch = "wasm32")]
mod boat;
#[cfg(target_arch = "wasm32")]
mod bridge;
#[cfg(any(test, target_arch = "wasm32"))]
mod schedule;
#[cfg(target_arch = "wasm32")]
mod timer;

#[cfg(target_arch = "wasm32")]
use std::sync::Arc;
#[cfg(target_arch = "wasm32")]
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(target_arch = "wasm32")]
use futures_util::future::try_join;
#[cfg(target_arch = "wasm32")]
use nacho_acp_host_boat::LeaseLock;
#[cfg(target_arch = "wasm32")]
use nacho_contracts::http::HttpResponse;
#[cfg(target_arch = "wasm32")]
use serde::{Deserialize, Serialize};
#[cfg(target_arch = "wasm32")]
use worker::{Env, State, Storage, send::SendWrapper};

#[cfg(target_arch = "wasm32")]
use boat::Connection;
#[cfg(target_arch = "wasm32")]
use schedule::{Grant, MAX_OPERATION, MINUTE, Schedule, Ticket};
#[cfg(target_arch = "wasm32")]
pub(crate) use timer::TimerPlugin;

#[cfg(target_arch = "wasm32")]
pub(crate) const INTERNAL_PATH: &str = "/internal/lease";
pub(crate) const ALARM_BUDGET_MS: u64 = 25_000;
pub(crate) const ALARM_RESCHEDULE_MS: u64 = 1_000;
#[cfg(target_arch = "wasm32")]
const TRANSITION_LEASE_MS: u64 = 25_000;
#[cfg(target_arch = "wasm32")]
const KEY: &str = "alarm-schedule-v1";
#[cfg(target_arch = "wasm32")]
const HEARTBEAT_KEY: &str = "last-turn-heartbeat-v1";
#[cfg(target_arch = "wasm32")]
const HEARTBEAT_PERSIST_INTERVAL_MS: u64 = 25_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AlarmBudget {
    started_at_ms: u64,
    budget_ms: u64,
}

impl AlarmBudget {
    pub(crate) fn new(started_at_ms: u64, budget_ms: u64) -> Self {
        Self {
            started_at_ms,
            budget_ms,
        }
    }

    pub(crate) fn remaining_ms(&self, now_ms: u64) -> u64 {
        let elapsed = now_ms.saturating_sub(self.started_at_ms);
        self.budget_ms.saturating_sub(elapsed)
    }
}

#[derive(Debug)]
pub(crate) struct FireOutcome {
    pub timers: Vec<ScheduleTimerReq>,
    pub reschedule_delay_ms: Option<u64>,
    pub processed_leases: usize,
    pub deferred_leases: usize,
    pub idle_maintenance: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IdleAction {
    Stop,
    Hold,
    Maintenance,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct LeaseCheck {
    pub ok: bool,
    pub idle_maintenance: bool,
}

#[cfg(target_arch = "wasm32")]
impl LeaseCheck {
    fn ok() -> Self {
        Self {
            ok: true,
            idle_maintenance: false,
        }
    }

    fn deferred() -> Self {
        Self {
            ok: false,
            idle_maintenance: false,
        }
    }
}

pub(crate) type AlarmFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, KernelError>> + 'a>>;
pub(crate) type DueTimers = Option<Vec<ScheduleTimerReq>>;

pub(crate) trait AlarmDriver {
    fn now_ms(&self) -> u64;
    fn check_lease<'a>(
        &'a self,
        vm: &'a str,
        epoch: u64,
        remaining_ms: u64,
        idle_action: IdleAction,
    ) -> AlarmFuture<'a, LeaseCheck>;
    fn take_timers<'a>(&'a self, remaining_ms: u64) -> AlarmFuture<'a, DueTimers>;
    fn reschedule<'a>(&'a self, delay_ms: u64) -> AlarmFuture<'a, ()>;
}

async fn defer_alarm<D: AlarmDriver>(
    driver: &D,
    processed_leases: usize,
    deferred_leases: usize,
    idle_maintenance: bool,
) -> Result<FireOutcome, KernelError> {
    driver.reschedule(ALARM_RESCHEDULE_MS).await?;
    Ok(FireOutcome {
        timers: Vec::new(),
        reschedule_delay_ms: Some(ALARM_RESCHEDULE_MS),
        processed_leases,
        deferred_leases,
        idle_maintenance,
    })
}

pub(crate) async fn fire_with_driver<D: AlarmDriver, F: Fn(&str) -> IdleAction>(
    driver: &D,
    due: &[(String, u64)],
    budget_ms: u64,
    idle_action_for_vm: F,
) -> Result<FireOutcome, KernelError> {
    let budget = AlarmBudget::new(driver.now_ms(), budget_ms);
    let mut processed = 0;
    let mut idle_maintenance = false;
    for (vm, epoch) in due {
        let remaining = budget.remaining_ms(driver.now_ms());
        if remaining == 0 {
            return defer_alarm(driver, processed, due.len() - processed, idle_maintenance).await;
        }
        let idle_action = idle_action_for_vm(vm);
        let check = driver
            .check_lease(vm, *epoch, remaining, idle_action)
            .await?;
        idle_maintenance |= check.idle_maintenance;
        if !check.ok {
            return defer_alarm(driver, processed, due.len() - processed, idle_maintenance).await;
        }
        processed += 1;
    }
    let remaining = budget.remaining_ms(driver.now_ms());
    if remaining == 0 {
        return defer_alarm(driver, processed, 0, idle_maintenance).await;
    }
    match driver.take_timers(remaining).await? {
        Some(timers) => Ok(FireOutcome {
            timers,
            reschedule_delay_ms: None,
            processed_leases: processed,
            deferred_leases: 0,
            idle_maintenance,
        }),
        None => defer_alarm(driver, processed, 0, idle_maintenance).await,
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) struct Owner {
    storage: SendWrapper<Storage>,
    transition: LeaseLock,
    env: Env,
    pool: bool,
    last_turn: Arc<AtomicU64>,
    last_persisted_turn: AtomicU64,
}

#[cfg(target_arch = "wasm32")]
#[derive(Serialize, Deserialize)]
pub(crate) enum Command {
    Acquire {
        vm: String,
        scope: String,
        deadline: u64,
    },
    Finish {
        ticket: Ticket,
        pending: Option<String>,
        completed: Option<String>,
    },
    Stop {
        vm: String,
        scope: String,
    },
    Invalidate {
        vm: String,
        scope: String,
    },
}

#[cfg(target_arch = "wasm32")]
#[derive(Serialize, Deserialize)]
pub(crate) enum Reply {
    Acquired(Ticket, Grant),
    Stopped(HttpResponse),
    Done,
}

#[cfg(target_arch = "wasm32")]
fn now() -> u64 {
    js_sys::Date::now() as u64
}

#[cfg(target_arch = "wasm32")]
fn failure(message: &str) -> KernelError {
    KernelError::plugin("lease", message)
}

#[cfg(target_arch = "wasm32")]
fn storage_error(err: worker::Error) -> KernelError {
    KernelError::plugin("alarm_storage", err.to_string())
}

#[cfg(target_arch = "wasm32")]
impl AlarmDriver for Owner {
    fn now_ms(&self) -> u64 {
        now()
    }

    fn check_lease<'a>(
        &'a self,
        vm: &'a str,
        epoch: u64,
        remaining_ms: u64,
        idle_action: IdleAction,
    ) -> AlarmFuture<'a, LeaseCheck> {
        Box::pin(async move {
            let work = self.transition.run(
                TRANSITION_LEASE_MS.min(remaining_ms),
                self.check(vm, epoch, idle_action),
            );
            match crate::deadline::within(remaining_ms, work).await {
                Some(result) => result,
                None => Ok(LeaseCheck::deferred()),
            }
        })
    }

    fn take_timers<'a>(&'a self, remaining_ms: u64) -> AlarmFuture<'a, DueTimers> {
        Box::pin(async move {
            let work = self
                .transition
                .run(TRANSITION_LEASE_MS.min(remaining_ms), self.take_timers());
            match crate::deadline::within(remaining_ms, work).await {
                Some(result) => result.map(Some),
                None => Ok(None),
            }
        })
    }

    fn reschedule<'a>(&'a self, delay_ms: u64) -> AlarmFuture<'a, ()> {
        Box::pin(async move {
            self.storage
                .set_alarm(delay_ms as i64)
                .await
                .map_err(storage_error)
        })
    }
}

#[cfg(target_arch = "wasm32")]
impl Owner {
    pub fn new(
        state: &State,
        env: &Env,
        pool: bool,
        last_turn: Arc<AtomicU64>,
    ) -> Self {
        Self {
            storage: SendWrapper::new(state.storage()),
            transition: LeaseLock::default(),
            env: env.clone(),
            pool,
            last_turn,
            last_persisted_turn: AtomicU64::new(0),
        }
    }

    pub(crate) async fn note_turn_heartbeat(&self, at: u64) {
        self.last_turn.store(at, Ordering::Relaxed);
        let prev = self.last_persisted_turn.load(Ordering::Relaxed);
        if at.saturating_sub(prev) < HEARTBEAT_PERSIST_INTERVAL_MS {
            return;
        }
        self.last_persisted_turn.store(at, Ordering::Relaxed);
        let _ = self.storage.put(HEARTBEAT_KEY, at).await;
    }

    async fn is_turn_active(&self, at: u64) -> bool {
        let mut last = self.last_turn.load(Ordering::Relaxed);
        if last == 0
            && let Ok(Some(saved)) = self.storage.get::<u64>(HEARTBEAT_KEY).await
        {
            self.last_turn.store(saved, Ordering::Relaxed);
            self.last_persisted_turn.store(saved, Ordering::Relaxed);
            last = saved;
        }
        last != 0 && crate::busy::recent(Some(last), at)
    }

    pub(crate) async fn schedule_detached(
        &self,
        request: ScheduleTimerReq,
    ) -> Result<(), KernelError> {
        if request.topic.trim().is_empty() || request.owner_plugin_id.trim().is_empty() {
            return Err(failure("Invalid timer request"));
        }
        let timer_id = request
            .timer_id
            .clone()
            .filter(|id| !id.is_empty())
            .ok_or_else(|| failure("Missing timer id"))?;
        let delay_ms = request.delay_ms.clamp(50, 86_400_000);
        self.transition
            .run(TRANSITION_LEASE_MS, async {
                let mut schedule = self.load().await?;
                let key = format!("{}/{timer_id}", request.owner_plugin_id);
                if !schedule.timers.contains_key(&key)
                    && schedule
                        .timers
                        .values()
                        .filter(|timer| timer.request.owner_plugin_id == request.owner_plugin_id)
                        .count()
                        >= 64
                {
                    return Err(failure("Timer limit reached"));
                }
                schedule.timers.insert(
                    key,
                    schedule::Timer {
                        at: now() + delay_ms,
                        request,
                    },
                );
                self.save(&mut schedule).await
            })
            .await
    }

    async fn load(&self) -> Result<Schedule, KernelError> {
        let saved = self
            .storage
            .get::<String>(KEY)
            .await
            .map_err(storage_error)?;
        let mut schedule: Schedule = match saved {
            Some(raw) => {
                serde_json::from_str(&raw).map_err(|_| failure("Invalid alarm schedule"))?
            }
            None => Schedule::default(),
        };
        schedule.stopping.retain(|_, deadline| *deadline > now());
        Ok(schedule)
    }

    pub(crate) async fn busy(&self) -> Result<bool, KernelError> {
        let schedule = self.load().await?;
        let now = now();
        Ok(schedule.leases.values().any(|lease| lease.busy(now)))
    }

    async fn save(&self, schedule: &mut Schedule) -> Result<(), KernelError> {
        if self.load().await?.revision != schedule.revision {
            return Err(failure("Superseded alarm transition"));
        }
        schedule.revision += 1;
        let raw = serde_json::to_string(schedule).map_err(|_| failure("Invalid alarm schedule"))?;
        let arm = async {
            match schedule.next_alarm() {
                Some(at) => {
                    self.storage
                        .set_alarm(at.saturating_sub(now()) as i64)
                        .await
                }
                None => self.storage.delete_alarm().await,
            }
        };
        try_join(self.storage.put(KEY, raw), arm)
            .await
            .map_err(storage_error)?;
        Ok(())
    }

    fn record_vm_expiry(&self, vm: &str, expires: Option<u64>) {
        if !self.pool {
            return;
        }
        let Ok(mut state) = boat::read(&self.storage, "acp_host_boat", "vm_state") else {
            worker::console_warn!("VM state expired read failed");
            return;
        };
        if state["sandbox_id"].as_str() != Some(vm) {
            return;
        }
        state["archive_after_ms"] = expires
            .map_or(serde_json::Value::Null, serde_json::Value::from);
        if expires.is_none() {
            state["verified_at_ms"] = serde_json::Value::from(0);
        }
        if let Err(error) = crate::storage_do::write_rows(
            &self.storage.sql(),
            &[("acp_host_boat", "vm_state", state)],
        ) {
            worker::console_warn!("VM state expiry sync failed: {}", error);
        }
    }

    fn connection(&self, vm: &str, scope: &str) -> Result<Connection, KernelError> {
        if vm.is_empty()
            || !vm
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
        {
            return Err(failure("Invalid VM identity"));
        }
        let cfg = Connection::load(&self.storage, &self.env, self.pool)?;
        if cfg.scope() != scope {
            return Err(failure("VM connection changed"));
        }
        Ok(cfg)
    }

    pub async fn hold_turn(&self) -> Result<serde_json::Value, KernelError> {
        let state = boat::read(&self.storage, "acp_host_boat", "vm_state")?;
        let vm = state["sandbox_id"]
            .as_str()
            .ok_or_else(|| failure("Missing VM binding"))?
            .to_owned();
        let scope = Connection::load(&self.storage, &self.env, true)?.scope();
        let reply = self
            .apply(Command::Acquire {
                vm,
                scope,
                deadline: now() + MAX_OPERATION,
            })
            .await?;
        let Reply::Acquired(ticket, _) = reply else {
            return Err(failure("Missing turn lease"));
        };
        Ok(serde_json::json!(ticket))
    }

    pub async fn release_turn(&self, ticket: serde_json::Value) {
        if let Ok(ticket) = serde_json::from_value(ticket) {
            let _ = self
                .apply(Command::Finish {
                    ticket,
                    pending: None,
                    completed: None,
                })
                .await;
        }
    }

    pub async fn apply(&self, command: Command) -> Result<Reply, KernelError> {
        self.transition
            .run(TRANSITION_LEASE_MS, self.apply_locked(command))
            .await
    }

    async fn apply_locked(&self, command: Command) -> Result<Reply, KernelError> {
        let mut schedule = self.load().await?;
        if let Command::Acquire { vm, .. }
        | Command::Stop { vm, .. }
        | Command::Invalidate { vm, .. } = &command
            && schedule.stopping.contains_key(vm)
        {
            return Err(failure("VM stop is still pending"));
        }
        let reply = match command {
            Command::Acquire {
                vm,
                scope,
                deadline,
            } => self.acquire(&mut schedule, vm, scope, deadline).await?,
            Command::Finish {
                ticket,
                pending,
                completed,
            } => {
                if !schedule.finish(&ticket, pending, completed, now()) {
                    return Ok(Reply::Done);
                }
                Reply::Done
            }
            Command::Stop { ref vm, ref scope } | Command::Invalidate { ref vm, ref scope } => {
                let cfg = self.connection(vm, scope)?;
                if schedule
                    .leases
                    .get(vm)
                    .is_some_and(|l| l.idle_at.is_none() || &l.scope != scope)
                {
                    return Err(failure("VM is in use"));
                }
                schedule.leases.remove(vm);
                if matches!(command, Command::Stop { .. }) {
                    return self.stop(&mut schedule, vm, cfg).await.map(Reply::Stopped);
                }
                Reply::Done
            }
        };
        self.save(&mut schedule).await?;
        Ok(reply)
    }

    async fn stop(
        &self,
        schedule: &mut Schedule,
        vm: &str,
        cfg: Connection,
    ) -> Result<HttpResponse, KernelError> {
        schedule.stopping.insert(vm.to_owned(), now() + MINUTE);
        self.save(schedule).await?;
        let response = cfg.stop(vm).await?;
        if (200..300).contains(&response.status) {
            self.record_vm_expiry(vm, None);
            schedule.stopping.remove(vm);
            self.save(schedule).await?;
        }
        Ok(response)
    }

    async fn acquire(
        &self,
        schedule: &mut Schedule,
        vm: String,
        scope: String,
        deadline: u64,
    ) -> Result<Reply, KernelError> {
        let cfg = self.connection(&vm, &scope)?;
        if deadline <= now() || deadline > now() + MAX_OPERATION {
            return Err(failure("Invalid operation deadline"));
        }
        let grant = match schedule.leases.get_mut(&vm) {
            Some(lease) if lease.scope != scope => return Err(failure("Stale VM binding")),
            Some(lease) if lease.renew_at > now() && lease.grant.expires > now() => {
                lease.grant.clone()
            }
            existing => {
                let grant = cfg.renew(&vm).await?;
                if let Some(lease) = existing {
                    lease.renewed(grant.clone(), now());
                }
                grant
            }
        };
        if deadline <= now() {
            return Err(failure("Operation expired before admission"));
        }
        self.record_vm_expiry(&vm, Some(grant.expires));
        let ticket = schedule.acquire(vm, scope, deadline, grant.clone());
        Ok(Reply::Acquired(ticket, grant))
    }

    pub async fn fire_with_idle_hook<F>(
        &self,
        idle_action_for_vm: F,
    ) -> Result<FireOutcome, KernelError>
    where
        F: Fn(&str) -> IdleAction,
    {
        let due = {
            let schedule = self.load().await?;
            schedule
                .leases
                .into_iter()
                .filter(|(_, lease)| lease.next_alarm() <= now())
                .map(|(vm, lease)| (vm, lease.owner_epoch))
                .collect::<Vec<_>>()
        };
        let outcome = fire_with_driver(
            self,
            &due,
            ALARM_BUDGET_MS,
            idle_action_for_vm,
        )
        .await?;
        if let Some(delay_ms) = outcome.reschedule_delay_ms {
            worker::console_warn!(
                "Alarm budget exhausted after {} lease(s) ({} deferred); rescheduled in {}ms",
                outcome.processed_leases,
                outcome.deferred_leases,
                delay_ms
            );
        }
        Ok(outcome)
    }

    async fn take_timers(&self) -> Result<Vec<ScheduleTimerReq>, KernelError> {
        let mut schedule = self.load().await?;
        let mut timers = Vec::new();
        schedule.timers.retain(|_, timer| {
            if timer.at > now() {
                return true;
            }
            timers.push(timer.request.clone());
            false
        });
        self.save(&mut schedule).await?;
        Ok(timers)
    }

    async fn stop_idle(
        &self,
        schedule: &mut Schedule,
        vm: &str,
        scope: &str,
    ) -> Result<LeaseCheck, KernelError> {
        schedule.leases.remove(vm);
        if let Ok(cfg) = self.connection(vm, scope) {
            let response = self.stop(schedule, vm, cfg).await?;
            if !(200..300).contains(&response.status) {
                worker::console_warn!("Idle stop unconfirmed, leaving VM to archive");
            }
            return Ok(LeaseCheck::ok());
        }
        self.save(schedule).await?;
        Ok(LeaseCheck::ok())
    }

    async fn renew_due_lease(
        &self,
        schedule: &mut Schedule,
        vm: &str,
        scope: &str,
        now: u64,
    ) -> Result<Option<u64>, KernelError> {
        let cfg = self.connection(vm, scope);
        if let Some(lease) = schedule.leases.get_mut(vm) {
            lease.renew_at = now + 10_000;
        }
        self.save(schedule).await?;
        match cfg {
            Ok(cfg) => match cfg.renew(vm).await {
                Ok(grant) => {
                    let expires = grant.expires;
                    if let Some(lease) = schedule.leases.get_mut(vm) {
                        lease.renewed(grant, now);
                    }
                    Ok(Some(expires))
                }
                Err(err) => {
                    worker::console_warn!("VM renewal failed for {}: {}; retry scheduled", vm, err);
                    Ok(None)
                }
            },
            Err(err) => {
                worker::console_warn!("VM renewal skipped for {}: {}; retry scheduled", vm, err);
                Ok(None)
            }
        }
    }

    async fn check(
        &self,
        vm: &str,
        epoch: u64,
        idle_action: IdleAction,
    ) -> Result<LeaseCheck, KernelError> {
        let mut schedule = self.load().await?;
        let next = schedule.next_epoch();
        let now = now();
        let active_turn = self.is_turn_active(now).await;
        let Some(lease) = schedule.leases.get_mut(vm) else {
            return Ok(LeaseCheck::ok());
        };
        if lease.owner_epoch != epoch || lease.next_alarm() > now {
            return Ok(LeaseCheck::ok());
        }
        if active_turn {
            lease.keep_alive(now.saturating_add(MAX_OPERATION), now);
        }
        lease.expire_with_activity(now, active_turn);
        lease.owner_epoch = next;
        let scope = lease.scope.clone();
        let mut idle_maintenance = false;
        if !active_turn && lease.idle_at.is_some_and(|idle| idle <= now) {
            match idle_action {
                IdleAction::Stop => return self.stop_idle(&mut schedule, vm, &scope).await,
                IdleAction::Hold => lease.idle_at = Some(now + 60_000),
                IdleAction::Maintenance => {
                    lease.idle_at = Some(now + 60_000);
                    idle_maintenance = true;
                }
            }
        }
        let renew_due = lease.renew_at <= now;
        let renewed_expiry = if renew_due {
            self.renew_due_lease(&mut schedule, vm, &scope, now).await?
        } else {
            None
        };
        self.save(&mut schedule).await?;
        if let Some(expires) = renewed_expiry {
            self.record_vm_expiry(vm, Some(expires));
        }
        Ok(LeaseCheck {
            ok: true,
            idle_maintenance,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::pin::pin;
    use std::task::{Context, Poll, Waker};

    use serde_json::json;

    use super::*;

    fn block_on<F: Future>(fut: F) -> F::Output {
        let mut fut = pin!(fut);
        let mut cx = Context::from_waker(Waker::noop());
        match fut.as_mut().poll(&mut cx) {
            Poll::Ready(out) => out,
            Poll::Pending => panic!("unexpected pending future in alarm test"),
        }
    }

    struct FakeDriver {
        now: Cell<u64>,
        step_advance_ms: u64,
        timeout_lease_at: Option<usize>,
        timeout_timers: bool,
        timers_to_return: Vec<ScheduleTimerReq>,
        checked: RefCell<Vec<(String, u64)>>,
        reschedules: RefCell<Vec<u64>>,
        timers_called: Cell<bool>,
    }

    impl FakeDriver {
        fn new(step_advance_ms: u64) -> Self {
            Self {
                now: Cell::new(1_000),
                step_advance_ms,
                timeout_lease_at: None,
                timeout_timers: false,
                timers_to_return: Vec::new(),
                checked: RefCell::new(Vec::new()),
                reschedules: RefCell::new(Vec::new()),
                timers_called: Cell::new(false),
            }
        }
    }

    impl AlarmDriver for FakeDriver {
        fn now_ms(&self) -> u64 {
            self.now.get()
        }

        fn check_lease<'a>(
            &'a self,
            vm: &'a str,
            _epoch: u64,
            remaining_ms: u64,
            idle_action: IdleAction,
        ) -> AlarmFuture<'a, LeaseCheck> {
            Box::pin(async move {
                let idx = self.checked.borrow().len();
                self.checked.borrow_mut().push((vm.to_owned(), remaining_ms));
                self.now.set(self.now.get() + self.step_advance_ms);
                let ok = self.timeout_lease_at != Some(idx);
                Ok(LeaseCheck {
                    ok,
                    idle_maintenance: ok && idle_action == IdleAction::Maintenance,
                })
            })
        }

        fn take_timers<'a>(&'a self, _remaining_ms: u64) -> AlarmFuture<'a, DueTimers> {
            Box::pin(async move {
                self.timers_called.set(true);
                if self.timeout_timers {
                    Ok(None)
                } else {
                    Ok(Some(self.timers_to_return.clone()))
                }
            })
        }

        fn reschedule<'a>(&'a self, delay_ms: u64) -> AlarmFuture<'a, ()> {
            Box::pin(async move {
                self.reschedules.borrow_mut().push(delay_ms);
                Ok(())
            })
        }
    }

    fn due_leases() -> Vec<(String, u64)> {
        vec![("vm-1".into(), 1), ("vm-2".into(), 2), ("vm-3".into(), 3)]
    }

    fn sample_timer() -> ScheduleTimerReq {
        ScheduleTimerReq {
            timer_id: Some("t1".into()),
            delay_ms: 100,
            topic: "refresh".into(),
            payload: json!({}),
            owner_plugin_id: "nacho.test".into(),
        }
    }

    #[test]
    fn outer_budget_defers_remaining_leases_and_reschedules_gracefully() {
        let driver = FakeDriver::new(15_000);
        let outcome = block_on(fire_with_driver(
            &driver,
            &due_leases(),
            ALARM_BUDGET_MS,
            |_| IdleAction::Stop,
        ))
        .unwrap();
        assert_eq!(outcome.processed_leases, 2);
        assert_eq!(outcome.deferred_leases, 1);
        assert_eq!(outcome.reschedule_delay_ms, Some(ALARM_RESCHEDULE_MS));
        assert!(outcome.timers.is_empty());
        assert!(!driver.timers_called.get());
        assert_eq!(*driver.reschedules.borrow(), vec![ALARM_RESCHEDULE_MS]);
        assert_eq!(
            *driver.checked.borrow(),
            vec![("vm-1".into(), 25_000), ("vm-2".into(), 10_000)]
        );
    }

    #[test]
    fn mid_flight_lease_or_timer_timeout_triggers_graceful_reschedule() {
        let mut lease_timeout = FakeDriver::new(1_000);
        lease_timeout.timeout_lease_at = Some(1);
        let outcome = block_on(fire_with_driver(
            &lease_timeout,
            &due_leases(),
            ALARM_BUDGET_MS,
            |_| IdleAction::Stop,
        ))
        .unwrap();
        assert_eq!(outcome.processed_leases, 1);
        assert_eq!(outcome.deferred_leases, 2);
        assert_eq!(outcome.reschedule_delay_ms, Some(ALARM_RESCHEDULE_MS));
        assert!(!lease_timeout.timers_called.get());
        assert_eq!(
            *lease_timeout.reschedules.borrow(),
            vec![ALARM_RESCHEDULE_MS]
        );

        let mut timer_timeout = FakeDriver::new(1_000);
        timer_timeout.timeout_timers = true;
        let outcome = block_on(fire_with_driver(
            &timer_timeout,
            &due_leases(),
            ALARM_BUDGET_MS,
            |_| IdleAction::Stop,
        ))
        .unwrap();
        assert_eq!(outcome.processed_leases, 3);
        assert_eq!(outcome.deferred_leases, 0);
        assert_eq!(outcome.reschedule_delay_ms, Some(ALARM_RESCHEDULE_MS));
        assert!(timer_timeout.timers_called.get());
        assert_eq!(
            *timer_timeout.reschedules.borrow(),
            vec![ALARM_RESCHEDULE_MS]
        );
    }

    #[test]
    fn alarm_within_budget_drains_all_leases_and_timers_without_rescheduling() {
        let mut driver = FakeDriver::new(100);
        driver.timers_to_return = vec![sample_timer()];
        let outcome = block_on(fire_with_driver(
            &driver,
            &due_leases(),
            ALARM_BUDGET_MS,
            |_| IdleAction::Stop,
        ))
        .unwrap();
        assert_eq!(outcome.processed_leases, 3);
        assert_eq!(outcome.deferred_leases, 0);
        assert_eq!(outcome.reschedule_delay_ms, None);
        assert_eq!(outcome.timers.len(), 1);
        assert_eq!(outcome.timers[0].topic, "refresh");
        assert!(driver.reschedules.borrow().is_empty());
        assert!(!outcome.idle_maintenance);
    }

    #[test]
    fn idle_hook_marks_maintenance_outcome_without_blocking_budget() {
        let mut driver = FakeDriver::new(100);
        driver.timers_to_return = vec![sample_timer()];
        let outcome = block_on(fire_with_driver(
            &driver,
            &due_leases(),
            ALARM_BUDGET_MS,
            |_| IdleAction::Maintenance,
        ))
        .unwrap();
        assert!(outcome.idle_maintenance);
        assert_eq!(outcome.processed_leases, 3);
        assert_eq!(outcome.timers.len(), 1);
    }

    #[test]
    fn idle_hold_defers_without_starting_maintenance() {
        let mut driver = FakeDriver::new(100);
        driver.timers_to_return = vec![sample_timer()];
        let outcome = block_on(fire_with_driver(
            &driver,
            &due_leases(),
            ALARM_BUDGET_MS,
            |_| IdleAction::Hold,
        ))
        .unwrap();
        assert!(!outcome.idle_maintenance);
        assert_eq!(outcome.processed_leases, 3);
        assert_eq!(outcome.timers.len(), 1);
    }
}

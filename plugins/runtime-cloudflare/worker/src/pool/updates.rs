use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::Rc;

use futures_channel::oneshot;
use nacho_contracts::managed_updates::{ManagedUpdate, SetManagedUpdatePolicyReq, UpdateStatus};
use nacho_contracts::services;
use nacho_kernel::KernelError;
use serde_json::{Value, json};

use super::deploy_lease;

pub(crate) const PROXY_UPDATES: &str = "service.update_provider.acp_proxy";
pub(crate) const HARNESS_UPDATES: &str = "service.update_provider.harnesses";
pub(crate) const ACP_UI: &str = "service.ui.acp_remote";
const UPDATE_NAMESPACE: &str = "pool_updates";
const HELD_KEY: &str = "held";
const LAST_IDLE_KEY: &str = "last_idle_ms";
const IDLE_COOLDOWN_MS: u64 = 120_000;
const DRAIN_TIMEOUT_MS: u64 = 180_000;
const MANUAL_DRAIN_WAIT_MS: u64 = 25_000;

pub(crate) trait Kv {
    fn get(&self, namespace: &str, key: &str) -> Result<Option<Value>, KernelError>;
    fn put(&self, namespace: &str, key: &str, value: &Value) -> Result<(), KernelError>;
}

#[cfg(target_arch = "wasm32")]
impl Kv for worker::SqlStorage {
    fn get(&self, namespace: &str, key: &str) -> Result<Option<Value>, KernelError> {
        crate::storage_do::read_kv(self, namespace, key)
    }

    fn put(&self, namespace: &str, key: &str, value: &Value) -> Result<(), KernelError> {
        crate::storage_do::write_rows(self, &[(namespace, key, value.clone())])
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum UpdateTarget {
    Proxy,
    Harness(String),
    AllHarnesses,
}

impl UpdateTarget {
    fn conflicts(&self, harness_id: Option<&str>) -> bool {
        match self {
            Self::Proxy | Self::AllHarnesses => true,
            Self::Harness(id) => harness_id == Some(id.as_str()),
        }
    }

    fn matches_item(&self, service: &str, id: &str) -> bool {
        match self {
            Self::Proxy => service == PROXY_UPDATES && id == "proxy",
            Self::AllHarnesses => service == HARNESS_UPDATES,
            Self::Harness(harness) => service == HARNESS_UPDATES && harness == id,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UpdatePhase {
    Draining,
    Updating,
}

struct ActiveUpdate {
    target: UpdateTarget,
    phase: UpdatePhase,
    waiters: Vec<oneshot::Sender<()>>,
}

#[derive(Clone, Default)]
pub(crate) struct Coordinator {
    active: Rc<RefCell<Option<ActiveUpdate>>>,
}

pub(crate) struct ActiveGuard {
    coord: Coordinator,
    active: bool,
}

impl ActiveGuard {
    #[cfg(target_arch = "wasm32")]
    fn finish(mut self) {
        self.release();
        self.active = false;
    }

    fn release(&mut self) {
        if self.active {
            self.coord.release_active();
        }
    }
}

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        self.release();
    }
}

pub(crate) fn policy_key(service: &str, id: &str) -> String {
    format!("{service}:{id}")
}

pub(super) fn read_held<S: Kv>(store: &S) -> BTreeSet<String> {
    store
        .get(UPDATE_NAMESPACE, HELD_KEY)
        .ok()
        .flatten()
        .and_then(|value| serde_json::from_value(value).ok())
        .unwrap_or_default()
}

fn write_held<S: Kv>(store: &S, held: &BTreeSet<String>) -> Result<(), KernelError> {
    store.put(UPDATE_NAMESPACE, HELD_KEY, &json!(held))
}

fn last_idle_ms<S: Kv>(store: &S) -> u64 {
    store
        .get(UPDATE_NAMESPACE, LAST_IDLE_KEY)
        .ok()
        .flatten()
        .and_then(|value| value.as_u64())
        .unwrap_or_default()
}

fn manual_harness_target(input: &Value) -> UpdateTarget {
    let id = input["id"].as_str().unwrap_or_default();
    let ids: Vec<&str> = input["ids"]
        .as_array()
        .map(|items| items.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    if id == "*" || !ids.is_empty() {
        return if let [only] = ids.as_slice() {
            UpdateTarget::Harness((*only).to_owned())
        } else {
            UpdateTarget::AllHarnesses
        };
    }
    UpdateTarget::Harness(id.to_owned())
}

fn harness_id_target(input: &Value, key: &str) -> UpdateTarget {
    let id = input[key].as_str().unwrap_or_default().to_owned();
    UpdateTarget::Harness(id)
}

pub(crate) fn manual_target(service: &str, method: &str, input: &Value) -> Option<UpdateTarget> {
    match (service, method) {
        (PROXY_UPDATES, "apply") => Some(UpdateTarget::Proxy),
        (HARNESS_UPDATES, "apply") => Some(manual_harness_target(input)),
        (services::ACP_REMOTE, "update_harness") => Some(harness_id_target(input, "harness_id")),
        (services::ACP_REMOTE, "update_all_harnesses") => Some(UpdateTarget::AllHarnesses),
        (ACP_UI, "ui_action") if input["action_id"] == "update_harness" => {
            Some(harness_id_target(&input["payload"], "harness_id"))
        }
        (ACP_UI, "ui_action") if input["action_id"] == "update_all_harnesses" => {
            Some(UpdateTarget::AllHarnesses)
        }
        _ => None,
    }
}

#[cfg(target_arch = "wasm32")]
fn busy_response(service: &str) -> Result<Value, KernelError> {
    if service == services::ACP_REMOTE {
        return Err(KernelError::plugin(
            "acp_update_busy",
            "Another cloud update is already in progress.",
        ));
    }
    if service == ACP_UI {
        return Ok(json!({
            "ok": false,
            "message": "Another cloud update is already in progress.",
            "data": {"error": "acp_update_busy"}
        }));
    }
    Ok(json!({
        "ok": true,
        "outcome": "deferred_busy",
        "message": "Another cloud update is already in progress."
    }))
}

impl Coordinator {
    pub(crate) fn is_busy(&self) -> bool {
        self.active.borrow().is_some()
    }

    fn begin(&self, target: UpdateTarget, phase: UpdatePhase) -> Option<ActiveGuard> {
        let mut slot = self.active.borrow_mut();
        if slot.is_some() {
            return None;
        }
        *slot = Some(ActiveUpdate {
            target,
            phase,
            waiters: Vec::new(),
        });
        drop(slot);
        Some(ActiveGuard {
            coord: self.clone(),
            active: true,
        })
    }

    pub(crate) fn set_phase(&self, phase: UpdatePhase) {
        if let Some(active) = self.active.borrow_mut().as_mut() {
            active.phase = phase;
        }
    }

    fn release_active(&self) {
        let active = self.active.borrow_mut().take();
        if let Some(active) = active {
            for waiter in active.waiters {
                let _ = waiter.send(());
            }
        }
    }

    pub(crate) async fn wait_if_blocking(
        &self,
        harness_id: Option<&str>,
        allow_draining: bool,
        timeout_ms: u64,
    ) -> bool {
        let receiver = {
            let mut slot = self.active.borrow_mut();
            let Some(active) = slot.as_mut() else {
                return false;
            };
            let blocks_phase = !allow_draining || active.phase == UpdatePhase::Updating;
            let blocks_target = harness_id.is_none_or(|id| active.target.conflicts(Some(id)));
            if !blocks_phase || !blocks_target {
                return false;
            }
            let (sender, receiver) = oneshot::channel();
            active.waiters.push(sender);
            receiver
        };
        #[cfg(target_arch = "wasm32")]
        {
            let _ = crate::deadline::within(timeout_ms, receiver).await;
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let _ = timeout_ms;
            let _ = receiver.await;
        }
        true
    }

    pub(crate) fn overlay_list<S: Kv>(&self, service: &str, items: Value, _store: &S) -> Value {
        let Ok(mut list) = serde_json::from_value::<Vec<ManagedUpdate>>(items.clone()) else {
            return items;
        };
        let active = self
            .active
            .borrow()
            .as_ref()
            .map(|item| (item.target.clone(), item.phase));
        let busy = active.is_some();
        for item in &mut list {
            item.remote_auto_update = Some(true);
            if let Some((target, phase)) = active.as_ref()
                && target.matches_item(service, &item.id)
            {
                item.status = UpdateStatus::Updating;
                if *phase == UpdatePhase::Draining {
                    item.message = Some("Queued — waiting for active turn to finish…".into());
                }
            } else if !busy && item.status == UpdateStatus::Updating {
                item.status = if item.latest_version.is_some() {
                    UpdateStatus::Available
                } else {
                    UpdateStatus::Unchecked
                };
            }
        }
        serde_json::to_value(list).unwrap_or(items)
    }

    pub(crate) fn set_policy_in<S: Kv>(
        &self,
        service: &str,
        input: &Value,
        store: &S,
    ) -> Result<Value, KernelError> {
        let req: SetManagedUpdatePolicyReq = serde_json::from_value(input.clone())
            .map_err(|err| KernelError::Serialization(err.to_string()))?;
        if req.id.trim().is_empty() {
            return Err(KernelError::plugin("pool", "Invalid update policy"));
        }
        let mut held = read_held(store);
        let key = policy_key(service, &req.id);
        if req.enabled {
            held.remove(&key);
        } else {
            held.insert(key);
        }
        write_held(store, &held)?;
        Ok(json!({"ok": true, "id": req.id, "enabled": req.enabled}))
    }

    pub(crate) fn should_run_idle<S: Kv>(&self, store: &S, now: u64) -> bool {
        !self.is_busy()
            && !deploy_lease::has_barrier(store, now)
            && now.saturating_sub(last_idle_ms(store)) >= IDLE_COOLDOWN_MS
    }

    pub(crate) fn idle_action_for_vm<S: Kv>(
        &self,
        store: &S,
        vm: &str,
        now: u64,
    ) -> crate::alarm::IdleAction {
        let is_acp_vm = store
            .get("acp_host_boat", "vm_state")
            .ok()
            .flatten()
            .and_then(|value| value["sandbox_id"].as_str().map(str::to_owned))
            .is_some_and(|id| id == vm);
        if !is_acp_vm {
            return crate::alarm::IdleAction::Stop;
        }
        if self.is_busy() {
            return crate::alarm::IdleAction::Hold;
        }
        if self.should_run_idle(store, now) {
            return crate::alarm::IdleAction::Maintenance;
        }
        crate::alarm::IdleAction::Stop
    }

    pub(crate) fn mark_idle_started<S: Kv>(&self, store: &S, now: u64) {
        let _ = store.put(UPDATE_NAMESPACE, LAST_IDLE_KEY, &json!(now));
    }
}

#[cfg(target_arch = "wasm32")]
impl Coordinator {
    fn set_target(&self, target: UpdateTarget) {
        if let Some(active) = self.active.borrow_mut().as_mut() {
            active.target = target;
        }
    }

    pub(crate) async fn set_policy(
        &self,
        service: &str,
        input: Value,
        sql: &worker::SqlStorage,
        env: &worker::Env,
    ) -> Result<Value, KernelError> {
        let response = self.set_policy_in(service, &input, sql)?;
        crate::account::notify_pool_changed(env).await;
        Ok(response)
    }

    pub(crate) async fn run_manual(
        &self,
        runtime: &super::Runtime<'_>,
        service: &str,
        method: &str,
        input: Value,
    ) -> Result<Value, KernelError> {
        let Some(target) = manual_target(service, method, &input) else {
            let payload = nacho_kernel::Payload::json(&input)?;
            let output = runtime.kernel.call_service(service, method, payload).await?;
            return output.parse_json();
        };
        let now = js_sys::Date::now() as u64;
        let draining =
            turns_in_flight(runtime.owner, runtime.turn_gate, runtime.last_turn, now).await;
        let phase = if draining {
            UpdatePhase::Draining
        } else {
            UpdatePhase::Updating
        };
        let Some(guard) = self.begin(target, phase) else {
            return busy_response(service);
        };
        let payload = nacho_kernel::Payload::json(&input)?;
        let receiver = self.spawn_manual_task(
            runtime,
            guard,
            draining,
            (service.to_owned(), method.to_owned(), payload),
        );
        await_manual_outcome(draining, receiver).await
    }

    fn spawn_manual_task(
        &self,
        runtime: &super::Runtime<'_>,
        guard: ActiveGuard,
        draining: bool,
        call: (String, String, nacho_kernel::Payload),
    ) -> oneshot::Receiver<Result<nacho_kernel::Payload, KernelError>> {
        let coord = self.clone();
        let kernel = runtime.kernel.clone();
        let env = runtime.env.clone();
        let owner = std::sync::Arc::clone(runtime.owner);
        let turn_gate = runtime.turn_gate.clone();
        let last_turn = runtime.last_turn.clone();
        let (service_name, method_name, payload) = call;
        let (sender, receiver) = oneshot::channel();
        runtime.state.wait_until(async move {
            let _ = crate::account::notify_pool_changed(&env).await;
            let drained = !draining
                || wait_for_turns_drained(&owner, &turn_gate, &last_turn, DRAIN_TIMEOUT_MS).await;
            let outcome = if drained {
                coord.set_phase(UpdatePhase::Updating);
                let _ = crate::account::notify_pool_changed(&env).await;
                kernel.call_service(&service_name, &method_name, payload).await
            } else {
                Ok(nacho_kernel::Payload::json(&json!({
                    "ok": true,
                    "outcome": "deferred_busy",
                    "message": "Update timed out waiting for active turns."
                }))
                .unwrap_or_else(|_| nacho_kernel::Payload::empty()))
            };
            guard.finish();
            let _ = crate::account::notify_pool_changed(&env).await;
            let _ = sender.send(outcome);
        });
        receiver
    }

    pub(crate) fn spawn_queued_proxy_update(&self, runtime: &super::Runtime<'_>) {
        let now = js_sys::Date::now() as u64;
        let sql = runtime.state.storage().sql();
        if self.is_busy()
            || deploy_lease::has_barrier(&sql, now)
            || read_held(&sql).contains(&policy_key(PROXY_UPDATES, "proxy"))
        {
            return;
        }
        let Some(guard) = self.begin(UpdateTarget::Proxy, UpdatePhase::Draining) else {
            return;
        };
        let coord = self.clone();
        let kernel = runtime.kernel.clone();
        let env = runtime.env.clone();
        let owner = std::sync::Arc::clone(runtime.owner);
        let turn_gate = runtime.turn_gate.clone();
        let last_turn = runtime.last_turn.clone();
        runtime.state.wait_until(async move {
            let _ = crate::account::notify_pool_changed(&env).await;
            if wait_for_turns_drained(&owner, &turn_gate, &last_turn, DRAIN_TIMEOUT_MS).await {
                coord.set_phase(UpdatePhase::Updating);
                let _ = crate::account::notify_pool_changed(&env).await;
                if let Ok(payload) = nacho_kernel::Payload::json(&json!({
                    "id": "proxy",
                    "background": true
                })) {
                    let _ = kernel.call_service(PROXY_UPDATES, "apply", payload).await;
                }
            }
            guard.finish();
            let _ = crate::account::notify_pool_changed(&env).await;
        });
    }

    pub(crate) async fn run_idle_maintenance(&self, ctx: MaintenanceContext) {
        let now = js_sys::Date::now() as u64;
        let initial_turn = ctx.last_turn.get();
        if self.is_busy() || deploy_lease::has_barrier(&ctx.sql, now) {
            return;
        }
        let Some(guard) = self.begin(UpdateTarget::Proxy, UpdatePhase::Updating) else {
            return;
        };
        let _ = crate::account::notify_pool_changed(&ctx.env).await;
        let proceed = !user_busy(&ctx, initial_turn).await && self.idle_proxy(&ctx).await;
        if proceed && !user_busy(&ctx, initial_turn).await {
            self.idle_harnesses(&ctx, initial_turn).await;
        }
        guard.finish();
        let _ = crate::account::notify_pool_changed(&ctx.env).await;
    }

    async fn idle_proxy(&self, ctx: &MaintenanceContext) -> bool {
        let input = json!({"id": "proxy", "background": true});
        let Some(check) = call_json(ctx, PROXY_UPDATES, "check", &input).await else {
            return true;
        };
        if check["outcome"] == "deferred_busy" {
            return false;
        }
        if check["outcome"] != "applied" {
            return true;
        }
        let Some(applied) = call_json(ctx, PROXY_UPDATES, "apply", &input).await else {
            return true;
        };
        applied["outcome"] != "deferred_busy"
    }

    async fn idle_harnesses(&self, ctx: &MaintenanceContext, initial_turn: Option<u64>) {
        self.set_target(UpdateTarget::AllHarnesses);
        let check_input = json!({"id": "*", "background": true});
        if let Some(check) = call_json(ctx, HARNESS_UPDATES, "check", &check_input).await
            && check["outcome"] == "deferred_busy"
        {
            return;
        }
        let list_input = json!({"sidebar_only": false, "cached_only": false});
        let Some(list) = call_json(ctx, HARNESS_UPDATES, "list", &list_input).await else {
            return;
        };
        let Ok(items) = serde_json::from_value::<Vec<ManagedUpdate>>(list) else {
            return;
        };
        for item in items {
            if !item.can_apply {
                continue;
            }
            if user_busy(ctx, initial_turn).await {
                return;
            }
            self.set_target(UpdateTarget::Harness(item.id.clone()));
            let _ = crate::account::notify_pool_changed(&ctx.env).await;
            let input = json!({"id": item.id, "background": true});
            let Some(result) = call_json(ctx, HARNESS_UPDATES, "apply", &input).await else {
                continue;
            };
            if result["outcome"] == "deferred_busy" {
                return;
            }
        }
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) struct MaintenanceContext {
    pub kernel: nacho_kernel::Kernel,
    pub env: worker::Env,
    pub sql: worker::SqlStorage,
    pub alarms: std::sync::Arc<crate::alarm::Owner>,
    pub turn_gate: Rc<super::turn_gate::TurnGate>,
    pub last_turn: Rc<std::cell::Cell<Option<u64>>>,
}

#[cfg(target_arch = "wasm32")]
async fn await_manual_outcome(
    draining: bool,
    receiver: oneshot::Receiver<Result<nacho_kernel::Payload, KernelError>>,
) -> Result<Value, KernelError> {
    if draining {
        let Some(outcome) = crate::deadline::within(MANUAL_DRAIN_WAIT_MS, receiver).await else {
            return Ok(json!({
                "ok": true,
                "outcome": "deferred_busy",
                "queued": true,
                "message": "Queued — waiting for active turn to finish…"
            }));
        };
        return outcome
            .map_err(|_| KernelError::plugin("worker", "update cancelled"))??
            .parse_json();
    }
    let outcome = receiver
        .await
        .map_err(|_| KernelError::plugin("worker", "update cancelled"))?;
    outcome?.parse_json()
}

#[cfg(target_arch = "wasm32")]
pub(crate) async fn wait_for_barriers(
    updates: &Coordinator,
    turn_gate: &super::turn_gate::TurnGate,
    sql: &worker::SqlStorage,
    harness_id: Option<&str>,
    allow_draining: bool,
) {
    let deadline = js_sys::Date::now() as u64 + 60_000;
    loop {
        let now = js_sys::Date::now() as u64;
        if now >= deadline {
            return;
        }
        let remaining = deadline.saturating_sub(now);
        if updates
            .wait_if_blocking(harness_id, allow_draining, remaining)
            .await
        {
            continue;
        }
        let deploy_blocks = if allow_draining {
            deploy_lease::has_active_lease(sql, now)
        } else {
            deploy_lease::has_barrier(sql, now)
        };
        if deploy_blocks {
            let receiver = turn_gate.subscribe_barrier();
            let _ = crate::deadline::within(remaining.min(1_000), receiver).await;
            continue;
        }
        return;
    }
}

#[cfg(target_arch = "wasm32")]
async fn turns_in_flight(
    owner: &crate::alarm::Owner,
    turn_gate: &super::turn_gate::TurnGate,
    last_turn: &std::cell::Cell<Option<u64>>,
    now: u64,
) -> bool {
    turn_gate.has_active_turns(now)
        || crate::busy::recent(last_turn.get(), now)
        || owner.busy().await.unwrap_or(true)
}

#[cfg(target_arch = "wasm32")]
async fn wait_for_turns_drained(
    owner: &crate::alarm::Owner,
    turn_gate: &super::turn_gate::TurnGate,
    last_turn: &std::cell::Cell<Option<u64>>,
    timeout_ms: u64,
) -> bool {
    use std::time::Duration;

    let deadline = js_sys::Date::now() as u64 + timeout_ms;
    loop {
        let now = js_sys::Date::now() as u64;
        if !turns_in_flight(owner, turn_gate, last_turn, now).await {
            return true;
        }
        if now >= deadline {
            return false;
        }
        let remaining = deadline.saturating_sub(now);
        if let Some(receiver) = turn_gate.subscribe_idle(now) {
            let _ = crate::deadline::within(remaining, receiver).await;
            continue;
        }
        worker::Delay::from(Duration::from_millis(remaining.min(250))).await;
    }
}

#[cfg(target_arch = "wasm32")]
async fn user_busy(ctx: &MaintenanceContext, initial_turn: Option<u64>) -> bool {
    let now = js_sys::Date::now() as u64;
    if ctx.turn_gate.has_active_turns(now) {
        return true;
    }
    let current_turn = ctx.last_turn.get();
    if current_turn != initial_turn && crate::busy::recent(current_turn, now) {
        return true;
    }
    ctx.alarms.busy().await.unwrap_or(true)
}

#[cfg(target_arch = "wasm32")]
async fn call_json(
    ctx: &MaintenanceContext,
    service: &str,
    method: &str,
    input: &Value,
) -> Option<Value> {
    let payload = nacho_kernel::Payload::json(input).ok()?;
    let output = ctx.kernel.call_service(service, method, payload).await.ok()?;
    output.parse_json().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    #[derive(Default)]
    struct MemKv(RefCell<BTreeMap<(String, String), Value>>);

    impl Kv for MemKv {
        fn get(&self, namespace: &str, key: &str) -> Result<Option<Value>, KernelError> {
            Ok(self
                .0
                .borrow()
                .get(&(namespace.to_owned(), key.to_owned()))
                .cloned())
        }

        fn put(&self, namespace: &str, key: &str, value: &Value) -> Result<(), KernelError> {
            self.0
                .borrow_mut()
                .insert((namespace.to_owned(), key.to_owned()), value.clone());
            Ok(())
        }
    }

    #[test]
    fn draining_update_overlays_queued_message_and_blocks_conflicting_turns() {
        let coord = Coordinator::default();
        let store = MemKv::default();
        let guard = coord
            .begin(UpdateTarget::Proxy, UpdatePhase::Draining)
            .expect("guard");
        assert!(coord.is_busy());
        let list = json!([{
            "id": "proxy",
            "label": "ACP proxy",
            "category": "Daemon",
            "target": "Boat.dev",
            "status": "available",
            "auto_update": true,
            "can_apply": true
        }]);
        let overlaid = coord.overlay_list(PROXY_UPDATES, list, &store);
        assert_eq!(overlaid[0]["status"], "updating");
        assert_eq!(
            overlaid[0]["message"],
            "Queued — waiting for active turn to finish…"
        );
        drop(guard);
        assert!(!coord.is_busy());
    }

    #[test]
    fn wait_if_blocking_avoids_spin_on_non_conflicting_harness_and_waits_for_none() {
        use std::future::Future;
        use std::pin::pin;
        use std::task::{Context as TaskContext, Poll, Waker};

        let waker = Waker::noop();
        let mut cx = TaskContext::from_waker(waker);

        let coord = Coordinator::default();
        let guard = coord
            .begin(UpdateTarget::Harness("codex".into()), UpdatePhase::Draining)
            .expect("guard");

        let mut other = pin!(coord.wait_if_blocking(Some("claude-code"), false, 60_000));
        assert_eq!(other.as_mut().poll(&mut cx), Poll::Ready(false));

        let mut in_flight = pin!(coord.wait_if_blocking(Some("codex"), true, 60_000));
        assert_eq!(in_flight.as_mut().poll(&mut cx), Poll::Ready(false));

        let mut gate_waiter = pin!(coord.wait_if_blocking(None, false, 60_000));
        assert_eq!(gate_waiter.as_mut().poll(&mut cx), Poll::Pending);

        coord.set_phase(UpdatePhase::Updating);
        let mut updating_conflict = pin!(coord.wait_if_blocking(Some("codex"), true, 60_000));
        assert_eq!(updating_conflict.as_mut().poll(&mut cx), Poll::Pending);

        drop(guard);
        assert_eq!(gate_waiter.as_mut().poll(&mut cx), Poll::Ready(true));
        assert_eq!(updating_conflict.as_mut().poll(&mut cx), Poll::Ready(true));
    }
}

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::Rc;

#[cfg(target_arch = "wasm32")]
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
pub const PAUSE_GRACE_MS: u64 = 20_000;
pub const UPDATE_MAX_MS: u64 = 300_000;
#[cfg(target_arch = "wasm32")]
#[path = "pause.rs"]
pub(crate) mod pause;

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

#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, PartialEq, Eq)]
pub(crate) enum UpdateTarget {
    Worker,
    Proxy,
    Harness(String),
    AllHarnesses,
}

impl UpdateTarget {
    pub fn conflicts(&self, harness_id: Option<&str>) -> bool {
        match self {
            Self::Worker => true,
            Self::Proxy | Self::AllHarnesses => harness_id.is_some(),
            Self::Harness(id) => harness_id == Some(id.as_str()),
        }
    }

    fn matches_item(&self, service: &str, id: &str) -> bool {
        match self {
            Self::Worker => id == "worker",
            Self::Proxy => service == PROXY_UPDATES && id == "proxy",
            Self::AllHarnesses => service == HARNESS_UPDATES,
            Self::Harness(harness) => service == HARNESS_UPDATES && harness == id,
        }
    }
}

#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum UpdatePhase {
    Pausing,
    Updating,
    Resuming,
}
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug)]
pub struct DurableUpdateState {
    pub update_id: String,
    pub target: UpdateTarget,
    pub phase: UpdatePhase,
    pub started_at_ms: u64,
    pub pause_deadline_ms: u64,
    pub total_to_pause: usize,
    pub paused_count: usize,
    pub resumed_count: usize,
    pub lease_id: Option<u64>,
    pub build_id: String,
}
impl DurableUpdateState {
    pub fn new(target: UpdateTarget, now: u64, total: usize, build_id: String) -> Self {
        Self {
            update_id: format!("{build_id}-{now}"),
            target,
            phase: if total == 0 {
                UpdatePhase::Updating
            } else {
                UpdatePhase::Pausing
            },
            started_at_ms: now,
            pause_deadline_ms: now + PAUSE_GRACE_MS,
            total_to_pause: total,
            paused_count: 0,
            resumed_count: 0,
            lease_id: None,
            build_id,
        }
    }
    pub fn begin_resume(&mut self, outstanding: usize) {
        self.phase = UpdatePhase::Resuming;
        self.total_to_pause = self.resumed_count + outstanding;
    }
    pub fn blocks(&self, harness: Option<&str>) -> bool {
        self.phase != UpdatePhase::Resuming && self.target.conflicts(harness)
    }
    pub fn save(&self, store: &impl Kv) -> Result<(), KernelError> {
        store.put(UPDATE_NAMESPACE, "active_update", &json!(self))
    }
    pub fn message(&self, label: &str) -> String {
        match self.phase {
            UpdatePhase::Pausing => format!(
                "Pausing {}/{} active threads…",
                self.paused_count, self.total_to_pause
            ),
            UpdatePhase::Updating => format!("Installing {label}…"),
            UpdatePhase::Resuming => format!(
                "Resuming {}/{} threads…",
                self.resumed_count, self.total_to_pause
            ),
        }
    }
    pub fn recover(&self, now: u64, build: &str, lease: Option<u64>, running: bool) -> bool {
        self.phase == UpdatePhase::Resuming
            || now.saturating_sub(self.started_at_ms) >= UPDATE_MAX_MS
            || self.build_id != build
            || match self.lease_id {
                Some(id) => lease != Some(id),
                None => !running,
            }
    }
}
pub fn current(store: &impl Kv) -> Result<Option<DurableUpdateState>, KernelError> {
    store
        .get(UPDATE_NAMESPACE, "active_update")?
        .filter(|v| !v.is_null())
        .map(serde_json::from_value)
        .transpose()
        .map_err(|e| KernelError::Serialization(e.to_string()))
}
struct ActiveUpdate {
    target: UpdateTarget,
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

    pub(super) fn begin(&self, target: UpdateTarget) -> Option<ActiveGuard> {
        if self.is_busy() {
            return None;
        }
        *self.active.borrow_mut() = Some(ActiveUpdate { target });
        Some(ActiveGuard {
            coord: self.clone(),
            active: true,
        })
    }
    fn release_active(&self) {
        self.active.borrow_mut().take();
    }
    pub(crate) fn overlay_list<S: Kv>(&self, service: &str, items: Value, store: &S) -> Value {
        let Ok(mut list) = serde_json::from_value::<Vec<ManagedUpdate>>(items.clone()) else {
            return items;
        };
        let active = current(store).ok().flatten();
        let busy = active.is_some() || self.is_busy();
        for item in &mut list {
            item.remote_auto_update = Some(true);
            if let Some(a) = active
                .as_ref()
                .filter(|a| a.target.matches_item(service, &item.id))
            {
                item.status = UpdateStatus::Updating;
                item.message = Some(a.message(&item.label));
                item.active_pause_phase = Some(json!(a.phase).as_str().unwrap_or_default().into());
                item.can_force_pause = Some(a.phase == UpdatePhase::Pausing);
                item.can_cancel = item.can_force_pause;
            } else if self
                .active
                .borrow()
                .as_ref()
                .is_some_and(|a| a.target.matches_item(service, &item.id))
            {
                item.status = UpdateStatus::Updating;
                item.message = Some(format!("Installing {}…", item.label));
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
        if self.is_busy() || !matches!(current(store), Ok(None)) {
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
            let output = runtime
                .kernel
                .call_service(service, method, payload)
                .await?;
            return output.parse_json();
        };
        let sql = runtime.state.storage().sql();
        if current(&sql)?.is_some() || deploy_lease::has_barrier(&sql, pause::now()) {
            return busy_response(service);
        }
        let Some(guard) = self.begin(target.clone()) else {
            return busy_response(service);
        };
        let ctx = pause::Context::from_runtime(runtime);
        let kernel = runtime.kernel.clone();
        let service = service.to_owned();
        let method = method.to_owned();
        let payload = nacho_kernel::Payload::json(&input)?;
        let (tx, rx) = oneshot::channel();
        let id = ctx.start(target).await?;
        runtime.state.wait_until(async move {
            let pause = ctx.pause(&id).await;
            let cancelled = matches!(pause, Ok(false));
            let result = match pause {
                Ok(true) => kernel
                    .call_service(&service, &method, payload)
                    .await
                    .and_then(|v| v.parse_json::<Value>()),
                Ok(false) => {
                    Ok(json!({"ok":true,"outcome":"skipped","message":"Update cancelled."}))
                }
                Err(e) => Err(e),
            };
            guard.finish();
            if !cancelled && let Err(error) = ctx.resume_paused_for_update(&id).await {
                tracing::error!("Update resume scheduled for retry: {error}");
            }
            let _ = tx.send(result);
        });
        rx.await
            .map_err(|_| KernelError::plugin("update", "Update interrupted"))?
    }

    pub(crate) async fn run_idle_maintenance(&self, ctx: MaintenanceContext) {
        let now = js_sys::Date::now() as u64;
        let initial_turn = ctx.last_turn.get();
        if self.is_busy()
            || !matches!(current(&ctx.sql), Ok(None))
            || deploy_lease::has_barrier(&ctx.sql, now)
        {
            return;
        }
        let Some(guard) = self.begin(UpdateTarget::Proxy) else {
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
        if !ctx
            .turn_gate
            .conflicting_turns(&UpdateTarget::Proxy, pause::now())
            .is_empty()
        {
            return false;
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
    fn cancellation_and_install_completion_release_admission_before_ack() {
        for phase in [UpdatePhase::Pausing, UpdatePhase::Updating] {
            let db = MemKv::default();
            let mut state = DurableUpdateState::new(UpdateTarget::Worker, 100, 1, "a".into());
            state.phase = phase;
            assert!(state.blocks(None));
            state.begin_resume(3);
            state.save(&db).unwrap();
            let mut retry = current(&db).unwrap().unwrap();
            assert!(!retry.blocks(None));
            assert_eq!(retry.message("worker"), "Resuming 0/3 threads…");
            retry.resumed_count = 1;
            retry.begin_resume(2);
            assert_eq!(retry.message("worker"), "Resuming 1/3 threads…");
        }
    }
    #[test]
    fn durable_overlay_and_recovery() {
        assert!(manual_target(PROXY_UPDATES, "check", &json!({})).is_none());
        let db = MemKv::default();
        let mut a = DurableUpdateState::new(UpdateTarget::Proxy, 100, 2, "a".into());
        for phase in [
            UpdatePhase::Pausing,
            UpdatePhase::Updating,
            UpdatePhase::Resuming,
        ] {
            a.phase = phase;
            a.save(&db).unwrap();
            let restored = current(&db).unwrap().unwrap();
            assert!(restored.recover(101, "a", None, false));
            assert_eq!(
                restored.blocks(Some("codex")),
                phase != UpdatePhase::Resuming
            );
            assert!(!restored.blocks(None));
            let list = json!([{"id":"proxy","label":"Proxy","category":"daemon","target":"remote","status":"available"}]);
            let row = &Coordinator::default().overlay_list(PROXY_UPDATES, list, &db)[0];
            assert_eq!(row["message"], a.message("Proxy"));
            assert_eq!(row["can_cancel"], phase == UpdatePhase::Pausing);
        }
        a.lease_id = Some(5);
        a.phase = UpdatePhase::Updating;
        assert!(!a.recover(101, "a", Some(5), false));
        assert!(a.recover(101, "b", Some(5), false));
        assert!(a.recover(101, "a", None, false));
        assert!(a.recover(100 + UPDATE_MAX_MS, "a", Some(5), true));
    }
}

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
const IDLE_COOLDOWN_MS: u64 = 3_600_000;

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

struct ActiveUpdate {
    target: UpdateTarget,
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

    fn begin(&self, target: UpdateTarget) -> Option<ActiveGuard> {
        let mut slot = self.active.borrow_mut();
        if slot.is_some() {
            return None;
        }
        *slot = Some(ActiveUpdate {
            target,
            waiters: Vec::new(),
        });
        drop(slot);
        Some(ActiveGuard {
            coord: self.clone(),
            active: true,
        })
    }

    fn release_active(&self) {
        let active = self.active.borrow_mut().take();
        if let Some(active) = active {
            for waiter in active.waiters {
                let _ = waiter.send(());
            }
        }
    }

    pub(crate) async fn wait_if_conflicting(&self, harness_id: Option<&str>, timeout_ms: u64) {
        let receiver = {
            let mut slot = self.active.borrow_mut();
            let Some(active) = slot.as_mut() else {
                return;
            };
            if !active.target.conflicts(harness_id) {
                return;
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
    }

    pub(crate) fn overlay_list<S: Kv>(&self, service: &str, items: Value, store: &S) -> Value {
        let Ok(mut list) = serde_json::from_value::<Vec<ManagedUpdate>>(items.clone()) else {
            return items;
        };
        let held = read_held(store);
        let target = self
            .active
            .borrow()
            .as_ref()
            .map(|active| active.target.clone());
        let busy = target.is_some();
        for item in &mut list {
            item.remote_auto_update = Some(!held.contains(&policy_key(service, &item.id)));
            if target
                .as_ref()
                .is_some_and(|target| target.matches_item(service, &item.id))
            {
                item.status = UpdateStatus::Updating;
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
            && !deploy_lease::has_active_lease(store, now)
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
        let Some(guard) = self.begin(target) else {
            return busy_response(service);
        };
        let payload = nacho_kernel::Payload::json(&input)?;
        let kernel = runtime.kernel.clone();
        let env = runtime.env.clone();
        let service = service.to_owned();
        let method = method.to_owned();
        let (sender, receiver) = oneshot::channel();
        runtime.state.wait_until(async move {
            let _ = crate::account::notify_pool_changed(&env).await;
            let outcome = kernel.call_service(&service, &method, payload).await;
            guard.finish();
            let _ = crate::account::notify_pool_changed(&env).await;
            let _ = sender.send(outcome);
        });
        let outcome = receiver
            .await
            .map_err(|_| KernelError::plugin("worker", "update cancelled"))?;
        outcome?.parse_json()
    }

    pub(crate) async fn run_idle_maintenance(&self, ctx: MaintenanceContext) {
        let now = js_sys::Date::now() as u64;
        let initial_turn = ctx.last_turn.get();
        if self.is_busy() || deploy_lease::has_active_lease(&ctx.sql, now) {
            return;
        }
        let Some(guard) = self.begin(UpdateTarget::Proxy) else {
            return;
        };
        let _ = crate::account::notify_pool_changed(&ctx.env).await;
        let held = read_held(&ctx.sql);
        let proxy_enabled = !held.contains(&policy_key(PROXY_UPDATES, "proxy"));
        let proceed = !user_busy(&ctx, initial_turn).await
            && (!proxy_enabled || self.idle_proxy(&ctx).await);
        if proceed && !user_busy(&ctx, initial_turn).await {
            self.idle_harnesses(&ctx, &held, initial_turn).await;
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

    async fn idle_harnesses(
        &self,
        ctx: &MaintenanceContext,
        held: &BTreeSet<String>,
        initial_turn: Option<u64>,
    ) {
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
            if held.contains(&policy_key(HARNESS_UPDATES, &item.id)) || !item.can_apply {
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
    pub last_turn: Rc<std::cell::Cell<Option<u64>>>,
}

#[cfg(target_arch = "wasm32")]
async fn user_busy(ctx: &MaintenanceContext, initial_turn: Option<u64>) -> bool {
    let now = js_sys::Date::now() as u64;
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
    use std::collections::BTreeMap;
    use std::future::Future;
    use std::pin::{Pin, pin};
    use std::task::{Context as TaskContext, Poll, Waker};

    use super::*;

    #[derive(Default)]
    struct MemoryKv(RefCell<BTreeMap<(String, String), Value>>);

    impl Kv for MemoryKv {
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

    fn item(id: &str, status: &str, latest: Option<&str>) -> Value {
        json!({
            "id": id,
            "label": id,
            "category": "CLI",
            "target": "Boat",
            "current_version": "1",
            "current_build_id": null,
            "latest_version": latest,
            "latest_build_id": null,
            "status": status,
            "auto_update": true,
            "can_apply": true,
            "message": null
        })
    }

    fn poll_once<F: Future + ?Sized>(future: Pin<&mut F>) -> Poll<F::Output> {
        let mut cx = TaskContext::from_waker(Waker::noop());
        future.poll(&mut cx)
    }

    #[test]
    fn policy_toggle_stamps_remote_auto_update() {
        let coord = Coordinator::default();
        let store = MemoryKv::default();
        let items = json!([item("claude", "available", Some("2"))]);
        let listed = coord.overlay_list(HARNESS_UPDATES, items.clone(), &store);
        assert_eq!(listed[0]["remote_auto_update"], true);
        let response = coord
            .set_policy_in(
                HARNESS_UPDATES,
                &json!({"id": "claude", "enabled": false}),
                &store,
            )
            .unwrap();
        assert_eq!(response, json!({"ok": true, "id": "claude", "enabled": false}));
        let listed = coord.overlay_list(HARNESS_UPDATES, items.clone(), &store);
        assert_eq!(listed[0]["remote_auto_update"], false);
        coord
            .set_policy_in(
                HARNESS_UPDATES,
                &json!({"id": "claude", "enabled": true}),
                &store,
            )
            .unwrap();
        let listed = coord.overlay_list(HARNESS_UPDATES, items, &store);
        assert_eq!(listed[0]["remote_auto_update"], true);
    }

    #[test]
    fn overlay_marks_active_target_and_clears_stale_updating() {
        let coord = Coordinator::default();
        let store = MemoryKv::default();
        let stale = json!([
            item("claude", "updating", Some("2")),
            item("codex", "updating", None)
        ]);
        let cleared = coord.overlay_list(HARNESS_UPDATES, stale, &store);
        assert_eq!(cleared[0]["status"], "available");
        assert_eq!(cleared[1]["status"], "unchecked");
        let _guard = coord
            .begin(UpdateTarget::Harness("claude".into()))
            .unwrap();
        let listed = coord.overlay_list(
            HARNESS_UPDATES,
            json!([item("claude", "available", Some("2")), item("codex", "available", None)]),
            &store,
        );
        assert_eq!(listed[0]["status"], "updating");
        assert_eq!(listed[1]["status"], "available");
    }

    #[test]
    fn wait_if_conflicting_only_waits_for_matching_targets() {
        let coord = Coordinator::default();
        let guard = coord
            .begin(UpdateTarget::Harness("claude".into()))
            .unwrap();
        let other = coord.wait_if_conflicting(Some("codex"), 60_000);
        let mut other = pin!(other);
        assert!(matches!(poll_once(other.as_mut()), Poll::Ready(())));
        let matching = coord.wait_if_conflicting(Some("claude"), 60_000);
        let mut matching = pin!(matching);
        assert!(matches!(poll_once(matching.as_mut()), Poll::Pending));
        drop(guard);
        assert!(matches!(poll_once(matching.as_mut()), Poll::Ready(())));
        assert!(!coord.is_busy());
    }

    #[test]
    fn proxy_target_conflicts_with_any_harness() {
        let coord = Coordinator::default();
        let guard = coord.begin(UpdateTarget::Proxy).unwrap();
        let waiting = coord.wait_if_conflicting(Some("codex"), 60_000);
        let mut waiting = pin!(waiting);
        assert!(matches!(poll_once(waiting.as_mut()), Poll::Pending));
        drop(guard);
        assert!(matches!(poll_once(waiting.as_mut()), Poll::Ready(())));
    }

    #[test]
    fn idle_maintenance_respects_cooldown_busy_and_deploy_lease() {
        let coord = Coordinator::default();
        let store = MemoryKv::default();
        let start = 10_000_000;
        assert!(coord.should_run_idle(&store, start));
        coord.mark_idle_started(&store, start);
        assert!(!coord.should_run_idle(&store, start + IDLE_COOLDOWN_MS - 1));
        assert!(coord.should_run_idle(&store, start + IDLE_COOLDOWN_MS));
        let guard = coord.begin(UpdateTarget::Harness("claude".into())).unwrap();
        assert!(!coord.should_run_idle(&store, start + IDLE_COOLDOWN_MS * 2));
        drop(guard);
        let active_now = start + IDLE_COOLDOWN_MS * 2;
        let lease = deploy_lease::DeployLeaseState {
            active: Some(deploy_lease::ActiveDeployLease {
                lease_id: 1,
                device_id: "dev".into(),
                device_name: "Laptop".into(),
                target_build_id: "cf-2".into(),
                target_sequence: 2,
                acquired_at_ms: active_now,
                expires_at_ms: active_now + 60_000,
            }),
            ..Default::default()
        };
        deploy_lease::write_state(&store, &lease).unwrap();
        assert!(!coord.should_run_idle(&store, active_now));
        assert!(coord.should_run_idle(&store, active_now + 60_000));
    }

    #[test]
    fn idle_action_holds_acp_vm_while_update_is_active() {
        let coord = Coordinator::default();
        let store = MemoryKv::default();
        store
            .put("acp_host_boat", "vm_state", &json!({"sandbox_id": "vm-acp"}))
            .unwrap();
        let start = 10_000_000;
        assert_eq!(
            coord.idle_action_for_vm(&store, "vm-other", start),
            crate::alarm::IdleAction::Stop
        );
        assert_eq!(
            coord.idle_action_for_vm(&store, "vm-acp", start),
            crate::alarm::IdleAction::Maintenance
        );
        coord.mark_idle_started(&store, start);
        let guard = coord
            .begin(UpdateTarget::Harness("claude".into()))
            .unwrap();
        assert_eq!(
            coord.idle_action_for_vm(&store, "vm-acp", start + 60_000),
            crate::alarm::IdleAction::Hold
        );
        drop(guard);
        assert_eq!(
            coord.idle_action_for_vm(&store, "vm-acp", start + 60_000),
            crate::alarm::IdleAction::Stop
        );
    }

    #[test]
    fn manual_targets_cover_update_provider_acp_and_ui_entry_points() {
        assert_eq!(
            manual_target(PROXY_UPDATES, "apply", &json!({"id": "proxy"})),
            Some(UpdateTarget::Proxy)
        );
        assert_eq!(
            manual_target(HARNESS_UPDATES, "apply", &json!({"id": "claude"})),
            Some(UpdateTarget::Harness("claude".into()))
        );
        assert_eq!(
            manual_target(HARNESS_UPDATES, "apply", &json!({"id": "*"})),
            Some(UpdateTarget::AllHarnesses)
        );
        assert_eq!(
            manual_target(
                HARNESS_UPDATES,
                "apply",
                &json!({"id": "*", "ids": ["codex"]})
            ),
            Some(UpdateTarget::Harness("codex".into()))
        );
        assert_eq!(
            manual_target(
                services::ACP_REMOTE,
                "update_harness",
                &json!({"harness_id": "claude"})
            ),
            Some(UpdateTarget::Harness("claude".into()))
        );
        assert_eq!(
            manual_target(services::ACP_REMOTE, "update_all_harnesses", &Value::Null),
            Some(UpdateTarget::AllHarnesses)
        );
        assert_eq!(
            manual_target(
                ACP_UI,
                "ui_action",
                &json!({"action_id": "update_harness", "payload": {"harness_id": "codex"}})
            ),
            Some(UpdateTarget::Harness("codex".into()))
        );
        assert_eq!(
            manual_target(
                ACP_UI,
                "ui_action",
                &json!({"action_id": "update_all_harnesses", "payload": {}})
            ),
            Some(UpdateTarget::AllHarnesses)
        );
        assert_eq!(
            manual_target(ACP_UI, "ui_action", &json!({"action_id": "check_versions"})),
            None
        );
        assert_eq!(manual_target(PROXY_UPDATES, "list", &Value::Null), None);
    }
}

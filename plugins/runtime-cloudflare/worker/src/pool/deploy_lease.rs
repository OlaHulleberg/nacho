use nacho_kernel::KernelError;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::updates::{self, Kv};

pub(crate) const LEASE_TTL_MS: u64 = 360_000;

pub(super) const NAMESPACE: &str = "pool_updates";
pub(super) const LEASE_KEY: &str = "deploy_lease";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ActiveDeployLease {
    pub lease_id: u64,
    pub device_id: String,
    pub device_name: String,
    pub target_build_id: String,
    pub target_sequence: u64,
    pub acquired_at_ms: u64,
    pub expires_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PendingDeployLease {
    pub device_id: String,
    pub device_name: String,
    pub target_build_id: String,
    pub target_sequence: u64,
    pub requested_at_ms: u64,
    pub expires_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct DeployRollout {
    pub target_build_id: String,
    pub target_sequence: u64,
    pub outcome: String,
    pub device_id: String,
    pub device_name: String,
    pub updated_at_ms: u64,
    pub message: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct DeployLeaseState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active: Option<ActiveDeployLease>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending: Option<PendingDeployLease>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_rollout: Option<DeployRollout>,
    #[serde(default)]
    pub highest_sequence: u64,
    #[serde(default)]
    pub next_lease_id: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LeaseDecision {
    pub status: u16,
    pub body: Value,
}

pub(crate) struct DeployContext<'a> {
    pub build_id: &'a str,
    pub sequence: u64,
    pub now: u64,
    pub device_id: &'a str,
}

fn state_json(state: &DeployLeaseState) -> Value {
    serde_json::to_value(state).unwrap_or_default()
}

fn respond(status: u16, mut body: Value, state: &DeployLeaseState) -> LeaseDecision {
    body["state"] = state_json(state);
    LeaseDecision { status, body }
}

fn rollout_from(
    lease: ActiveDeployLease,
    outcome: &str,
    message: Option<String>,
    now: u64,
) -> DeployRollout {
    DeployRollout {
        target_build_id: lease.target_build_id,
        target_sequence: lease.target_sequence,
        outcome: outcome.to_owned(),
        device_id: lease.device_id,
        device_name: lease.device_name,
        updated_at_ms: now,
        message,
    }
}

pub(crate) fn reconcile(
    state: &mut DeployLeaseState,
    compiled_build_id: &str,
    compiled_sequence: u64,
    now: u64,
) -> bool {
    let mut changed = false;
    if state.highest_sequence < compiled_sequence {
        state.highest_sequence = compiled_sequence;
        changed = true;
    }
    if let Some(pending) = state.pending.as_ref() {
        let reached = compiled_build_id == pending.target_build_id
            || compiled_sequence >= pending.target_sequence;
        if reached || pending.expires_at_ms <= now {
            state.pending = None;
            changed = true;
        }
    }
    let Some(active) = state.active.clone() else {
        return changed;
    };
    let verified =
        compiled_build_id == active.target_build_id || compiled_sequence >= active.target_sequence;
    if verified {
        state.last_rollout = Some(rollout_from(active, "verified", None, now));
        state.active = None;
        state.pending = None;
        return true;
    }
    if active.expires_at_ms <= now {
        let message = Some("Deploy lease expired.".to_owned());
        state.last_rollout = Some(rollout_from(active, "expired", message, now));
        state.active = None;
        return true;
    }
    changed
}

pub(super) fn read_state<S: Kv>(store: &S) -> Result<DeployLeaseState, KernelError> {
    let saved = store.get(NAMESPACE, LEASE_KEY)?;
    Ok(saved
        .and_then(|value| serde_json::from_value(value).ok())
        .unwrap_or_default())
}

pub(super) fn write_state<S: Kv>(store: &S, state: &DeployLeaseState) -> Result<(), KernelError> {
    store.put(NAMESPACE, LEASE_KEY, &state_json(state))
}

pub(crate) fn has_barrier<S: Kv>(store: &S, now: u64) -> bool {
    let Ok(state) = read_state(store) else {
        return false;
    };
    state
        .active
        .as_ref()
        .is_some_and(|lease| lease.expires_at_ms > now)
        || state
            .pending
            .as_ref()
            .is_some_and(|lease| lease.expires_at_ms > now)
}

fn blocked_failed_build(state: &DeployLeaseState, target_build_id: &str) -> bool {
    state.last_rollout.as_ref().is_some_and(|rollout| {
        rollout.target_build_id == target_build_id
            && matches!(
                rollout.outcome.as_str(),
                "deploy_failed" | "health_mismatch"
            )
    })
}

fn existing_lease(
    state: &mut DeployLeaseState,
    ctx: &DeployContext<'_>,
    target_build: &str,
) -> Option<(LeaseDecision, bool)> {
    let active = state.active.as_ref()?;
    let same_device = active.device_id == ctx.device_id;
    let same_target = active.target_build_id == target_build;
    let lease_id = active.lease_id;
    let other_name = active.device_name.clone();
    if same_device && same_target {
        let expires = ctx.now + LEASE_TTL_MS;
        if let Some(lease) = state.active.as_mut() {
            lease.expires_at_ms = expires;
        }
        let body = json!({
            "status": "acquired",
            "lease_id": lease_id,
            "expires_at_ms": expires
        });
        return Some((respond(200, body, state), true));
    }
    let body = json!({
        "error": "lease_held",
        "message": format!("Updating via {other_name}…")
    });
    Some((respond(409, body, state), false))
}

fn grant_lease(
    state: &mut DeployLeaseState,
    ctx: &DeployContext<'_>,
    input: &Value,
    target_build: &str,
    target_sequence: u64,
) -> (LeaseDecision, bool) {
    state.next_lease_id += 1;
    let lease_id = state.next_lease_id;
    let expires = ctx.now + LEASE_TTL_MS;
    let device_name = input["device_name"].as_str().unwrap_or("Unknown device");
    state.pending = None;
    state.active = Some(ActiveDeployLease {
        lease_id,
        device_id: ctx.device_id.to_owned(),
        device_name: device_name.to_owned(),
        target_build_id: target_build.to_owned(),
        target_sequence,
        acquired_at_ms: ctx.now,
        expires_at_ms: expires,
    });
    let body = json!({
        "status": "acquired",
        "lease_id": lease_id,
        "expires_at_ms": expires
    });
    (respond(200, body, state), true)
}

fn apply_acquire(
    state: &mut DeployLeaseState,
    ctx: &DeployContext<'_>,
    input: &Value,
    pool_busy: bool,
) -> (LeaseDecision, bool) {
    let target_build = input["target_build_id"].as_str().unwrap_or_default();
    let target_sequence = input["target_sequence"].as_u64().unwrap_or_default();
    if target_build == ctx.build_id
        || target_sequence <= ctx.sequence
        || target_sequence <= state.highest_sequence
    {
        let body = json!({"status": "already_current"});
        return (respond(200, body, state), false);
    }
    if !input["interactive"].as_bool().unwrap_or(false) && blocked_failed_build(state, target_build)
    {
        let body = json!({
            "error": "build_already_attempted",
            "message": "This Worker build was already attempted."
        });
        return (respond(409, body, state), false);
    }
    if let Some(response) = existing_lease(state, ctx, target_build) {
        return response;
    }
    if pool_busy {
        return (
            respond(
                409,
                json!({"error":"pool_busy","outcome":"deferred_busy","message":"Update deferred while threads are busy."}),
                state,
            ),
            false,
        );
    }
    grant_lease(state, ctx, input, target_build, target_sequence)
}

fn apply_finish(
    state: &mut DeployLeaseState,
    ctx: &DeployContext<'_>,
    input: &Value,
) -> (LeaseDecision, bool) {
    let lease_id = input["lease_id"].as_u64().unwrap_or_default();
    let outcome = input["outcome"].as_str().unwrap_or_default();
    let matches = state
        .active
        .as_ref()
        .is_some_and(|lease| lease.device_id == ctx.device_id && lease.lease_id == lease_id);
    if matches && let Some(lease) = state.active.take() {
        if outcome == "verified" {
            state.highest_sequence = state.highest_sequence.max(lease.target_sequence);
        }
        let message = input["message"].as_str().map(str::to_owned);
        state.last_rollout = Some(rollout_from(lease, outcome, message, ctx.now));
        let body = json!({"status": "finished"});
        return (respond(200, body, state), true);
    }
    let already_verified = state.active.is_none()
        && outcome == "verified"
        && state.last_rollout.as_ref().is_some_and(|rollout| {
            rollout.outcome == "verified" && rollout.device_id == ctx.device_id
        });
    if already_verified {
        let body = json!({"status": "already_verified"});
        return (respond(200, body, state), false);
    }
    let body = json!({"error": "stale_lease"});
    (respond(409, body, state), false)
}

pub(super) fn apply_post(
    state: &mut DeployLeaseState,
    ctx: &DeployContext<'_>,
    input: &Value,
    pool_busy: bool,
) -> (LeaseDecision, bool) {
    let changed = reconcile(state, ctx.build_id, ctx.sequence, ctx.now);
    let (decision, mutated) = match input["action"].as_str() {
        Some("acquire") => apply_acquire(state, ctx, input, pool_busy),
        Some("finish") => apply_finish(state, ctx, input),
        _ => {
            let body = json!({"error": "invalid_request"});
            (respond(400, body, state), false)
        }
    };
    (decision, changed || mutated)
}

#[cfg(target_arch = "wasm32")]
async fn pool_is_busy(runtime: &super::Runtime<'_>, now: u64) -> Result<bool, KernelError> {
    Ok(runtime.owner.busy().await?
        || runtime.turn_gate.has_active_turns(now)
        || crate::busy::recent(runtime.last_turn.get(), now)
        || runtime.updates.is_busy())
}

#[cfg(target_arch = "wasm32")]
enum Prepared {
    Skipped,
    Ready(String, updates::ActiveGuard),
    Cancelled,
}

#[cfg(target_arch = "wasm32")]
async fn prepare_worker(
    runtime: &super::Runtime<'_>,
    pause: &updates::pause::Context,
    ctx: &DeployContext<'_>,
    state: &DeployLeaseState,
    input: &Value,
) -> Result<Prepared, KernelError> {
    if input["action"] != "acquire"
        || input["pause_active"] != true
        || input["interactive"] != true
        || updates::current(&pause.sql)?.is_some()
        || runtime.updates.is_busy()
        || apply_post(&mut state.clone(), ctx, input, false).0.body["status"] != "acquired"
    {
        return Ok(Prepared::Skipped);
    }
    let guard = runtime
        .updates
        .begin(updates::UpdateTarget::Worker)
        .ok_or_else(|| KernelError::plugin("busy", "Update in progress"))?;
    let id = pause.start(updates::UpdateTarget::Worker).await?;
    match pause.pause(&id).await {
        Ok(true) => Ok(Prepared::Ready(id, guard)),
        Ok(false) => Ok(Prepared::Cancelled),
        Err(e) => {
            pause.resume_paused_for_update(&id).await?;
            Err(e)
        }
    }
}
#[cfg(target_arch = "wasm32")]
async fn evaluate_post(
    runtime: &super::Runtime<'_>,
    sql: &worker::SqlStorage,
    build: (&str, u64),
    device_id: &str,
    input: &Value,
) -> Result<(LeaseDecision, bool), KernelError> {
    let pause = updates::pause::Context::from_runtime(runtime);
    let acquire = input["action"] == "acquire";
    let busy = acquire
        && (pool_is_busy(runtime, updates::pause::now()).await?
            || updates::current(sql)?.is_some());
    let mut state = read_state(sql)?;
    let mut ctx = DeployContext {
        build_id: build.0,
        sequence: build.1,
        now: updates::pause::now(),
        device_id,
    };
    let ticket = match prepare_worker(runtime, &pause, &ctx, &state, input).await? {
        Prepared::Skipped => None,
        Prepared::Ready(id, guard) => {
            ctx.now = updates::pause::now();
            state = read_state(sql)?;
            Some((id, guard))
        }
        Prepared::Cancelled => {
            let body = json!({"error": "update_cancelled", "message": "Update cancelled."});
            return Ok((respond(409, body, &read_state(sql)?), false));
        }
    };
    let (decision, changed) = apply_post(&mut state, &ctx, input, busy && ticket.is_none());
    if changed {
        write_state(sql, &state)?;
    }
    if let Some((id, _guard)) = ticket {
        if let Some(mut a) = updates::current(sql)?.filter(|a| a.update_id == id)
            && let Some(lease) = decision.body["lease_id"].as_u64()
        {
            a.lease_id = Some(lease);
            a.save(sql)?;
        } else {
            pause.resume_paused_for_update(&id).await?;
        }
    }
    if changed {
        pause.reconcile(false).await?;
        crate::account::notify_pool_changed(runtime.env).await;
    }
    Ok((decision, changed))
}

#[cfg(target_arch = "wasm32")]
async fn handle_post(
    runtime: &super::Runtime<'_>,
    sql: &worker::SqlStorage,
    build: (&str, u64),
    req: &mut worker::Request,
) -> Result<worker::Response, KernelError> {
    use crate::worker_app::{json_failure, json_response, worker_failure};

    let body = req.text().await.map_err(worker_failure)?;
    let input: Value = serde_json::from_str(&body).map_err(json_failure)?;
    let device_id = req
        .headers()
        .get(crate::account::edge::DEVICE)
        .ok()
        .flatten()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "unknown".to_owned());
    let (decision, _) = evaluate_post(runtime, sql, build, &device_id, &input).await?;
    json_response(&decision.body, decision.status)
}

#[cfg(target_arch = "wasm32")]
pub(super) async fn dispatch(
    runtime: &super::Runtime<'_>,
    req: &mut worker::Request,
) -> Result<worker::Response, KernelError> {
    use crate::worker_app::json_response;

    let sql = runtime.state.storage().sql();
    let release = crate::worker_app::release();
    let build_id = release["build_id"].as_str().unwrap_or("local");
    let sequence = release["sequence"].as_u64().unwrap_or_default();
    let now = js_sys::Date::now() as u64;
    match req.method().as_ref() {
        "GET" => {
            let mut state = read_state(&sql)?;
            if reconcile(&mut state, build_id, sequence, now) {
                write_state(&sql, &state)?;
                let _ = crate::account::notify_pool_changed(runtime.env).await;
            }
            updates::pause::Context::from_runtime(runtime)
                .reconcile(false)
                .await?;
            let mut value = json!(state);
            value["conflicting_turns"] = json!(
                runtime
                    .turn_gate
                    .conflicting_turns(&updates::UpdateTarget::Worker, now)
                    .len()
            );
            if let Some(a) =
                updates::current(&sql)?.filter(|a| a.target == updates::UpdateTarget::Worker)
            {
                value["active_pause_phase"] = json!(a.phase);
                value["progress"] = json!(a.message("Worker"));
            }
            json_response(&value, 200)
        }
        "POST" => handle_post(runtime, &sql, (build_id, sequence), req).await,
        _ => json_response(&json!({"error": "not_found"}), 404),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context<'a>(
        build_id: &'a str,
        sequence: u64,
        now: u64,
        device: &'a str,
    ) -> DeployContext<'a> {
        DeployContext {
            build_id,
            sequence,
            now,
            device_id: device,
        }
    }

    fn acquire(device_name: &str, build: &str, sequence: u64, interactive: bool) -> Value {
        json!({
            "action": "acquire",
            "device_name": device_name,
            "target_build_id": build,
            "target_sequence": sequence,
            "interactive": interactive
        })
    }

    fn finish(lease_id: u64, outcome: &str) -> Value {
        json!({"action": "finish", "lease_id": lease_id, "outcome": outcome})
    }

    fn granted() -> (DeployLeaseState, u64) {
        let mut state = DeployLeaseState::default();
        let ctx = context("cf-1", 1, 1_000, "dev-a");
        let (decision, _) = apply_post(
            &mut state,
            &ctx,
            &acquire("Laptop", "cf-2", 2, false),
            false,
        );
        assert_eq!(decision.status, 200);
        let id = state.active.as_ref().unwrap().lease_id;
        (state, id)
    }

    #[test]
    fn finish_is_fenced_by_device_and_lease_id() {
        let (mut state, lease_id) = granted();
        let wrong_device = context("cf-1", 1, 2_000, "dev-b");
        let (decision, changed) = apply_post(
            &mut state,
            &wrong_device,
            &finish(lease_id, "verified"),
            false,
        );
        assert_eq!(decision.status, 409);
        assert_eq!(decision.body["error"], "stale_lease");
        assert!(!changed);
        assert!(state.active.is_some());
        let same_device = context("cf-1", 1, 2_000, "dev-a");
        let (decision, _) = apply_post(
            &mut state,
            &same_device,
            &finish(lease_id + 1, "verified"),
            false,
        );
        assert_eq!(decision.body["error"], "stale_lease");
        assert!(state.active.is_some());
        let (decision, changed) = apply_post(
            &mut state,
            &same_device,
            &finish(lease_id, "verified"),
            false,
        );
        assert_eq!(decision.status, 200);
        assert_eq!(decision.body["status"], "finished");
        assert!(changed);
        assert!(state.active.is_none());
        assert_eq!(state.last_rollout.as_ref().unwrap().outcome, "verified");
    }

    #[test]
    fn finish_verified_advances_high_water_and_replays_already_verified() {
        let (mut state, lease_id) = granted();
        let ctx = context("cf-1", 1, 2_000, "dev-a");
        let (decision, _) = apply_post(&mut state, &ctx, &finish(lease_id, "verified"), false);
        assert_eq!(decision.body["status"], "finished");
        assert_eq!(state.highest_sequence, 2);
        let (decision, changed) =
            apply_post(&mut state, &ctx, &finish(lease_id, "verified"), false);
        assert_eq!(decision.status, 200);
        assert_eq!(decision.body["status"], "already_verified");
        assert!(!changed);
        let (decision, _) =
            apply_post(&mut state, &ctx, &acquire("Laptop", "cf-2", 2, true), false);
        assert_eq!(decision.body["status"], "already_current");
    }

    #[test]
    fn lease_finish_releases_paused_threads_for_every_outcome() {
        for outcome in ["verified", "deploy_failed", "health_mismatch"] {
            let (mut state, id) = granted();
            let mut active = updates::DurableUpdateState::new(
                updates::UpdateTarget::Worker,
                1000,
                2,
                "cf-1".into(),
            );
            active.lease_id = Some(id);
            active.phase = updates::UpdatePhase::Updating;
            let ctx = context("cf-1", 1, 2000, "dev-a");
            let (decision, changed) = apply_post(&mut state, &ctx, &finish(id, outcome), false);
            assert!(changed);
            assert_eq!(decision.status, 200);
            assert!(active.recover(2000, "cf-1", state.active.map(|v| v.lease_id), false));
            active.begin_resume(3);
            assert!(!active.blocks(None));
            assert!(!active.blocks(Some("codex")));
        }
    }

    #[test]
    fn busy_background_never_queues() {
        let mut state = DeployLeaseState::default();
        let ctx = context("old", 1, 100, "dev");
        let (decision, _) = apply_post(&mut state, &ctx, &acquire("dev", "new", 2, false), true);
        assert_eq!(decision.body["outcome"], "deferred_busy");
        assert!(state.pending.is_none() && state.active.is_none());
    }
    #[test]
    fn restart_or_expiry_releases_update() {
        for (build, now) in [("cf-2", 2000), ("cf-1", LEASE_TTL_MS + 2000)] {
            let (mut state, id) = granted();
            let mut a = updates::DurableUpdateState::new(
                updates::UpdateTarget::Worker,
                1000,
                1,
                "cf-1".into(),
            );
            a.lease_id = Some(id);
            assert!(reconcile(&mut state, build, 1, now));
            assert!(a.recover(now, build, state.active.map(|l| l.lease_id), false));
        }
    }
}

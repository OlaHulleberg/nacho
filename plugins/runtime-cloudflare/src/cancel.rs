use std::collections::BTreeMap;
use std::sync::{LazyLock, Mutex};

use nacho_contracts::http::{HttpRequest, HttpResponse, HttpStreamStateRes};
use nacho_contracts::services;
use nacho_contracts::tools::{CancelTurnReq, TurnStatusReq, TurnStatusRes};
use serde_json::{Value, json};

use crate::api::{
    CloudflareConfig, auth_headers, emit_updated, finish_turn_local, load_config, post_json,
    sync_remote_events, worker_endpoint,
};
use crate::host::{Host, HostError, call_json, encode};
use crate::store;

const STATUS_PROBE_TIMEOUT_MS: u64 = 4_000;
const STATUS_PROBE_INTERVAL_MS: u64 = 3_000;
const CANCEL_TIMEOUT_MS: u64 = 5_000;

static ACTIVE_TURNS: LazyLock<Mutex<BTreeMap<String, usize>>> =
    LazyLock::new(|| Mutex::new(BTreeMap::new()));
static LAST_PROBED_MS: LazyLock<Mutex<BTreeMap<String, u64>>> =
    LazyLock::new(|| Mutex::new(BTreeMap::new()));

pub(crate) struct LocalTurnGuard {
    session_id: String,
}

impl Drop for LocalTurnGuard {
    fn drop(&mut self) {
        let mut guard = ACTIVE_TURNS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(count) = guard.get_mut(&self.session_id) {
            if *count <= 1 {
                guard.remove(&self.session_id);
            } else {
                *count -= 1;
            }
        }
    }
}

pub(crate) fn begin_local_turn(session_id: &str) -> LocalTurnGuard {
    let mut guard = ACTIVE_TURNS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *guard.entry(session_id.to_owned()).or_insert(0) += 1;
    LAST_PROBED_MS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .remove(session_id);
    LocalTurnGuard {
        session_id: session_id.to_owned(),
    }
}

pub(crate) fn has_active_turns() -> bool {
    !ACTIVE_TURNS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .is_empty()
}

pub(crate) fn is_local_turn_active(session_id: &str) -> bool {
    ACTIVE_TURNS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(session_id)
        .is_some_and(|&count| count > 0)
}

pub(crate) async fn cancel_turn<H: Host>(
    host: &H,
    request: CancelTurnReq,
) -> Result<Value, HostError> {
    let config = load_config(host).await?;
    let _ = store::put(host, "loop_cancel", &request.session_id, &true).await;
    let action = format!("service/{}/cancel_turn", services::LOOP);
    let url = worker_endpoint(&config, &request.session_id, &action);
    let remote = post_json::<_, _, Value>(host, &config, &url, &request).await;
    cancel_remote_acp(host, &config, &request.session_id).await;
    if !is_local_turn_active(&request.session_id) {
        finish_turn_local(host, &request.session_id).await;
        let _ = emit_updated(host).await;
    }
    remote?;
    Ok(Value::Null)
}

async fn cancel_remote_acp<H: Host>(host: &H, config: &CloudflareConfig, session_id: &str) {
    let action = format!("service/{}/cancel_session", services::ACP_REMOTE);
    let url = worker_endpoint(config, session_id, &action);
    let body = json!({ "session_id": session_id }).to_string();
    let mut headers = auth_headers(config);
    headers.insert("content-type".to_owned(), "application/json".to_owned());
    let req = HttpRequest {
        method: "POST".to_owned(),
        url,
        headers,
        body: Some(body),
        timeout_ms: Some(CANCEL_TIMEOUT_MS),
    };
    let _ = call_json::<_, _, HttpResponse>(host, services::HTTP, "request", &req).await;
}

pub(crate) async fn is_locally_cancelled<H: Host>(host: &H, session_id: &str) -> bool {
    store::get::<bool, _>(host, "loop_cancel", session_id)
        .await
        .ok()
        .flatten()
        == Some(true)
}

pub(crate) async fn clear_local_cancel<H: Host>(host: &H, session_id: &str) {
    store::delete(host, "loop_cancel", session_id).await;
}

fn starting(id: &str, status: &Value) -> bool {
    is_local_turn_active(id)
        || status["starting_until_ms"]
            .as_i64()
            .is_some_and(|until| until > crate::release::now_ms())
}

async fn stream_state(host: &impl Host, id: &str) -> Option<HttpStreamStateRes> {
    call_json(
        host,
        services::HTTP,
        "stream_state",
        &json!({"session_id":id}),
    )
    .await
    .ok()
}

pub(crate) async fn local_writer(host: &impl Host, id: &str, status: &Value) -> bool {
    starting(id, status)
        || stream_state(host, id)
            .await
            .is_some_and(|state| state.active_stream)
}

pub(crate) async fn turn_status<H: Host>(
    host: &H,
    request: TurnStatusReq,
) -> Result<Value, HostError> {
    let (local, status) = read_local_status(host, &request.session_id).await;
    if !local.running
        || starting(&request.session_id, &status)
        || stream_state(host, &request.session_id)
            .await
            .is_some_and(|state| state.active_stream || state.active_watch)
    {
        return encode(&local);
    }
    if !should_probe_remote(&request.session_id) {
        return encode(&local);
    }
    let Ok(config) = load_config(host).await else {
        return encode(&local);
    };
    let resolved = reconcile_orphaned_status(host, &config, local).await;
    encode(&resolved)
}

async fn read_local_status<H: Host>(host: &H, session_id: &str) -> (TurnStatusRes, Value) {
    let value = store::get::<Value, _>(host, "loop_status", session_id)
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
    let status = TurnStatusRes {
        session_id: session_id.to_owned(),
        running: value
            .get("running")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        step: value.get("step").and_then(Value::as_u64).unwrap_or(0) as u32,
        detail: value
            .get("detail")
            .and_then(Value::as_str)
            .map(str::to_owned),
    };
    (status, value)
}

async fn reconcile_orphaned_status<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    local: TurnStatusRes,
) -> TurnStatusRes {
    let url = worker_endpoint(config, &local.session_id, "turn/status");
    let req = HttpRequest {
        method: "GET".to_owned(),
        url,
        headers: auth_headers(config),
        body: None,
        timeout_ms: Some(STATUS_PROBE_TIMEOUT_MS),
    };
    let Ok(resp) = call_json::<_, _, HttpResponse>(host, services::HTTP, "request", &req).await
    else {
        return local;
    };
    if resp.status == 404 {
        return heal_local_stale(host, config, &local.session_id, local.step).await;
    }
    if resp.status >= 400 {
        return local;
    }
    let Ok(remote) = serde_json::from_str::<TurnStatusRes>(&resp.body) else {
        return local;
    };
    if !remote.running {
        return heal_local_stale(host, config, &local.session_id, remote.step).await;
    }
    remote
}

async fn heal_local_stale<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    session_id: &str,
    step: u32,
) -> TurnStatusRes {
    let failed = sync_remote_events(host, config, session_id).await.is_err();
    let (local, status) = read_local_status(host, session_id).await;
    if failed || local_writer(host, session_id, &status).await {
        return local;
    }
    finish_turn_local(host, session_id).await;
    let _ = emit_updated(host).await;
    TurnStatusRes {
        session_id: session_id.to_owned(),
        running: false,
        step,
        detail: None,
    }
}

fn should_probe_remote(session_id: &str) -> bool {
    let now = crate::release::now_ms().max(0) as u64;
    let mut guard = LAST_PROBED_MS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(&prev) = guard.get(session_id)
        && now > 0
        && now.saturating_sub(prev) < STATUS_PROBE_INTERVAL_MS
    {
        return false;
    }
    guard.insert(session_id.to_owned(), now);
    true
}

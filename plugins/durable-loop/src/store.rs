#[cfg(not(target_arch = "wasm32"))]
use std::collections::HashMap;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Mutex, OnceLock};

use nacho_contracts::agent::{LoopCheckpoint, PreModelMessage, SteerReq};
use nacho_contracts::services;
use nacho_contracts::session::{
    AppendEventReq, CheckpointGetReq, CheckpointGetRes, CheckpointSaveReq,
};
use nacho_contracts::storage::{KvDeleteReq, KvGetReq, KvGetRes, KvListReq, KvListRes, KvPutReq};
use nacho_contracts::tools::TurnStatusRes;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_json, call_void};

const STATUS_NS: &str = "loop_status";
const CANCEL_NS: &str = "loop_cancel";
const STREAM_NS: &str = "loop_stream";
const INBOX_NS: &str = "loop_inbox";
const EXTERNAL_CONV_NS: &str = "loop_external_conv";
const EXTERNAL_RECOVERY_NS: &str = "loop_external_recovery";
const RUNTIME_THREADS_NS: &str = "runtime_threads";
const CHECKPOINTS_NS: &str = "checkpoints";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct LoopStatus {
    #[serde(default)]
    pub running: bool,
    #[serde(default)]
    pub paused_for_update: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external: Option<bool>,
    #[serde(default)]
    pub step: u32,
    #[serde(default)]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_attempt: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ExternalRecoveryState {
    pub turn_id: u64,
    pub attempts: u32,
    pub last_error_code: String,
    pub last_error_message: String,
}

pub(crate) async fn load<H: Host>(
    host: &H,
    session_id: &str,
) -> Result<Option<LoopCheckpoint>, HostError> {
    let request = CheckpointGetReq {
        session_id: session_id.to_owned(),
    };
    let response: CheckpointGetRes =
        call_json(host, services::SESSION, "get_checkpoint", &request).await?;
    let Some(value) = response.checkpoint else {
        return Ok(None);
    };
    let mut checkpoint = LoopCheckpoint::deserialize(&value)
        .map_err(|error| HostError::new("checkpoint_decode", error.to_string()))?;
    checkpoint.model_config.api_key = None;
    if value["model_config"].get("api_key").is_some()
        && matches!(
            checkpoint.phase,
            nacho_contracts::agent::LoopPhase::PendingExternal { .. }
        )
    {
        let _ = compare_checkpoint(host, value, &checkpoint).await;
    }
    Ok(Some(checkpoint))
}

fn checkpoint_value(checkpoint: &LoopCheckpoint) -> Result<Value, HostError> {
    let mut value = crate::host::encode(checkpoint)?;
    if let Some(config) = value["model_config"].as_object_mut() {
        config.remove("api_key");
    }
    Ok(value)
}

pub(crate) async fn require_local(host: &impl Host, session_id: &str) -> Result<(), HostError> {
    let request = KvGetReq {
        namespace: RUNTIME_THREADS_NS.into(),
        key: session_id.into(),
    };
    let owner: KvGetRes = call_json(host, services::STORAGE, "kv_get", &request).await?;
    if let Some(value) = owner.value {
        let id: String = crate::host::decode(value)?;
        if id != "local" {
            return Err(HostError::new(
                "runtime_unavailable",
                format!("This thread belongs to runtime {id}. Enable or reconnect it and retry."),
            ));
        }
    }
    Ok(())
}

pub(crate) async fn save<H: Host>(host: &H, checkpoint: &LoopCheckpoint) -> Result<(), HostError> {
    let value = checkpoint_value(checkpoint)?;
    let request = CheckpointSaveReq {
        session_id: checkpoint.session_id.clone(),
        checkpoint: value,
    };
    call_void(host, services::SESSION, "save_checkpoint", &request).await
}

pub(crate) async fn append<H: Host>(
    host: &H,
    session_id: &str,
    kind: &str,
    mut payload: Value,
) -> Result<(), HostError> {
    if matches!(
        kind,
        "user_message" | "assistant_message" | "cancelled" | "error" | "empty_response"
    ) {
        payload["timestamp_ms"] = json!(crate::driver::now_ms());
    }
    let request = AppendEventReq {
        session_id: session_id.to_owned(),
        kind: kind.to_owned(),
        payload,
    };
    call_void(host, services::SESSION, "append_event", &request).await?;
    if kind == "user_message" {
        delete_key(host, "loop_pending_user", session_id).await;
    }
    Ok(())
}

pub(crate) async fn append_context<H: Host>(host: &H, checkpoint: &LoopCheckpoint) {
    let prompt_tokens = checkpoint.prompt_usage.map_or(0, |usage| usage.prompt_tokens);
    let event = json!({
        "prompt_tokens": prompt_tokens,
        "context_window": checkpoint.context_window,
    });
    let _ = append(host, &checkpoint.session_id, "context_updated", event).await;
}

pub(crate) async fn start_turn<H: Host>(host: &H, session_id: &str) {
    clear_cancel(host, session_id).await;
    clear_external_recovery(host, session_id).await;
    let status = LoopStatus {
        running: true,
        external: None,
        paused_for_update: false,
        step: 0,
        detail: Some("Thinking...".to_owned()),
        owner: Some("loop".to_owned()),
        recovery_attempt: None,
    };
    let _ = put_status(host, session_id, &status).await;
}

pub(crate) async fn set_detail<H: Host>(host: &H, session_id: &str, step: u32, detail: &str) {
    let mut status = load_status(host, session_id).await;
    status.running = true;
    status.paused_for_update = false;
    status.step = step;
    status.detail = Some(detail.to_owned());
    status.owner = Some("loop".to_owned());
    let _ = put_status(host, session_id, &status).await;
}

pub(crate) async fn resume_external<H: Host>(host: &H, session: &str) -> Result<(), HostError> {
    let mut status = load_status(host, session).await;
    status.running = true;
    status.paused_for_update = false;
    status.external = Some(true);
    status.detail = None;
    status.owner = Some("loop".to_owned());
    status.recovery_attempt = None;
    put_status(host, session, &status).await
}

pub(crate) async fn mark_external_recovering<H: Host>(
    host: &H,
    session_id: &str,
    attempt: u32,
    detail: &str,
) {
    let mut status = load_status(host, session_id).await;
    status.running = true;
    status.paused_for_update = false;
    status.external = Some(true);
    status.detail = Some(detail.to_owned());
    status.owner = Some("loop".to_owned());
    status.recovery_attempt = Some(attempt);
    let _ = put_status(host, session_id, &status).await;
}

pub(crate) async fn is_actively_running<H: Host>(
    host: &H,
    session_id: &str,
) -> Result<bool, HostError> {
    let status = get_status(host, session_id).await?.unwrap_or_default();
    Ok(status.running && status.recovery_attempt.is_none())
}

pub(crate) async fn is_recovering<H: Host>(host: &H, session_id: &str) -> bool {
    load_status(host, session_id).await.recovery_attempt.is_some()
}

pub(crate) async fn commit_external<H: Host>(
    host: &H,
    previous: &LoopCheckpoint,
    checkpoint: &LoopCheckpoint,
) -> Result<bool, HostError> {
    compare_checkpoint(host, checkpoint_value(previous)?, checkpoint).await
}

async fn compare_checkpoint(
    host: &impl Host,
    expected: Value,
    checkpoint: &LoopCheckpoint,
) -> Result<bool, HostError> {
    let request = nacho_contracts::storage::KvComparePutReq {
        write: KvPutReq {
            namespace: CHECKPOINTS_NS.to_owned(),
            key: checkpoint.session_id.clone(),
            value: checkpoint_value(checkpoint)?,
        },
        expected: Some(expected),
    };
    call_json(host, services::STORAGE, "kv_compare_put", &request).await
}

pub(crate) async fn resume_turn<H: Host>(host: &H, session_id: &str, step: u32) {
    let mut status = load_status(host, session_id).await;
    status.running = true;
    status.paused_for_update = false;
    status.step = step;
    let _ = put_status(host, session_id, &status).await;
}

pub(crate) async fn touch<H: Host>(host: &H, checkpoint: &LoopCheckpoint) {
    let mut status = load_status(host, &checkpoint.session_id).await;
    status.running = true;
    status.paused_for_update = false;
    status.step = checkpoint.step;
    let _ = put_status(host, &checkpoint.session_id, &status).await;
}

pub(crate) async fn finish_turn<H: Host>(host: &H, session_id: &str) {
    let mut status = load_status(host, session_id).await;
    if status.paused_for_update || status.recovery_attempt.is_some() {
        return;
    }
    clear_stream(host, session_id).await;
    clear_cancel(host, session_id).await;
    status.running = false;
    status.external = None;
    status.paused_for_update = false;
    status.detail = None;
    status.recovery_attempt = None;
    let _ = put_status(host, session_id, &status).await;
}

pub(crate) async fn finish_turn_force<H: Host>(host: &H, session_id: &str) {
    clear_external_recovery(host, session_id).await;
    clear_stream(host, session_id).await;
    clear_cancel(host, session_id).await;
    let mut status = load_status(host, session_id).await;
    status.running = false;
    status.external = None;
    status.paused_for_update = false;
    status.detail = None;
    status.recovery_attempt = None;
    let _ = put_status(host, session_id, &status).await;
}

pub(crate) async fn external_recovery<H: Host>(
    host: &H,
    session_id: &str,
) -> Option<ExternalRecoveryState> {
    let request = KvGetReq {
        namespace: EXTERNAL_RECOVERY_NS.to_owned(),
        key: session_id.to_owned(),
    };
    call_json::<_, _, KvGetRes>(host, services::STORAGE, "kv_get", &request)
        .await
        .ok()
        .and_then(|response| response.value)
        .and_then(|value| serde_json::from_value(value).ok())
}

pub(crate) async fn save_external_recovery<H: Host>(
    host: &H,
    session_id: &str,
    state: &ExternalRecoveryState,
) {
    let Ok(value) = serde_json::to_value(state) else {
        return;
    };
    let request = KvPutReq {
        namespace: EXTERNAL_RECOVERY_NS.to_owned(),
        key: session_id.to_owned(),
        value,
    };
    let _ = call_void(host, services::STORAGE, "kv_put", &request).await;
}

pub(crate) async fn clear_external_recovery<H: Host>(host: &H, session_id: &str) {
    delete_key(host, EXTERNAL_RECOVERY_NS, session_id).await;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ExternalReceipt {
    pub service: String,
    pub turn_id: u64,
}

pub(crate) async fn external_receipt<H: Host>(
    host: &H,
    session_id: &str,
) -> Option<ExternalReceipt> {
    let request = KvGetReq {
        namespace: EXTERNAL_CONV_NS.to_owned(),
        key: session_id.to_owned(),
    };
    call_json::<_, _, KvGetRes>(host, services::STORAGE, "kv_get", &request)
        .await
        .ok()
        .and_then(|response| response.value)
        .and_then(|value| serde_json::from_value(value).ok())
}

pub(crate) async fn save_external_receipt<H: Host>(
    host: &H,
    session_id: &str,
    receipt: &ExternalReceipt,
) {
    let Ok(value) = serde_json::to_value(receipt) else {
        return;
    };
    let request = KvPutReq {
        namespace: EXTERNAL_CONV_NS.to_owned(),
        key: session_id.to_owned(),
        value,
    };
    let _ = call_void(host, services::STORAGE, "kv_put", &request).await;
}

pub(crate) async fn clear_stream<H: Host>(host: &H, session_id: &str) {
    delete_key(host, STREAM_NS, session_id).await;
}

async fn delete_key<H: Host>(host: &H, namespace: &str, session_id: &str) {
    let request = KvDeleteReq {
        namespace: namespace.to_owned(),
        key: session_id.to_owned(),
    };
    let _ = call_void(host, services::STORAGE, "kv_delete", &request).await;
}

pub(crate) async fn clear_cancel<H: Host>(host: &H, session_id: &str) {
    delete_key(host, CANCEL_NS, session_id).await;
}

async fn cancel_requested<H: Host>(host: &H, session_id: &str) -> bool {
    let request = KvGetReq {
        namespace: CANCEL_NS.to_owned(),
        key: session_id.to_owned(),
    };
    call_json::<_, _, KvGetRes>(host, services::STORAGE, "kv_get", &request)
        .await
        .is_ok_and(|response| response.value.is_some())
}

pub(crate) async fn is_cancelled<H: Host>(host: &H, session_id: &str) -> bool {
    cancel_requested(host, session_id).await
}

pub(crate) async fn cancel<H: Host>(host: &H, session_id: &str) -> Result<(), HostError> {
    let request = KvPutReq {
        namespace: CANCEL_NS.to_owned(),
        key: session_id.to_owned(),
        value: Value::Bool(true),
    };
    call_void(host, services::STORAGE, "kv_put", &request).await
}

pub(crate) async fn status<H: Host>(
    host: &H,
    session_id: &str,
) -> Result<TurnStatusRes, HostError> {
    let status = get_status(host, session_id).await?.unwrap_or_default();
    let detail = if cancel_requested(host, session_id).await {
        Some("Stopping...".to_owned())
    } else {
        status.detail
    };
    Ok(TurnStatusRes {
        session_id: session_id.to_owned(),
        running: status.running,
        step: status.step,
        detail,
    })
}

async fn get_status<H: Host>(host: &H, session_id: &str) -> Result<Option<LoopStatus>, HostError> {
    let request = KvGetReq {
        namespace: STATUS_NS.to_owned(),
        key: session_id.to_owned(),
    };
    let response: KvGetRes = call_json(host, services::STORAGE, "kv_get", &request).await?;
    match response.value {
        Some(value) => serde_json::from_value(value)
            .map(Some)
            .map_err(|error| HostError::new("status_decode", error.to_string())),
        None => Ok(None),
    }
}

async fn load_status<H: Host>(host: &H, session_id: &str) -> LoopStatus {
    get_status(host, session_id)
        .await
        .ok()
        .flatten()
        .unwrap_or_default()
}

async fn put_status<H: Host>(
    host: &H,
    session_id: &str,
    status: &LoopStatus,
) -> Result<(), HostError> {
    let value = serde_json::to_value(status)
        .map_err(|error| HostError::new("status_encode", error.to_string()))?;
    let request = KvPutReq {
        namespace: STATUS_NS.to_owned(),
        key: session_id.to_owned(),
        value,
    };
    call_void(host, services::STORAGE, "kv_put", &request).await
}

pub(crate) async fn reset_stale_running<H: Host>(host: &H) {
    let request = KvListReq {
        namespace: STATUS_NS.to_owned(),
        prefix: String::new(),
    };
    let Ok(response): Result<KvListRes, _> =
        call_json(host, services::STORAGE, "kv_list", &request).await
    else {
        return;
    };
    for entry in response.entries {
        let has_inline_claim = status_has_inline_claim(&entry.value);
        if let Ok(mut status) = serde_json::from_value::<LoopStatus>(entry.value)
            && status.running
        {
            if (status.recovery_attempt.is_some() || status.external == Some(true))
                && crate::external::rearm(host, &entry.key).await
            {
                continue;
            }
            if status.recovery_attempt.is_some()
                || status.owner.as_deref() == Some("loop")
                || (status.detail.is_none() && !has_inline_claim)
                || (status.external == Some(true)
                    && !has_inline_claim
                    && status.owner.is_none()
                    && load(host, &entry.key).await.ok().flatten().is_some_and(|cp| {
                        matches!(
                            cp.phase,
                            nacho_contracts::agent::LoopPhase::PendingExternal { .. }
                        )
                    }))
            {
                status.running = false;
                status.external = None;
                status.paused_for_update = false;
                status.detail = None;
                status.recovery_attempt = None;
                let _ = crate::followups::steering::release(host, &entry.key, u64::MAX).await;
                let _ = put_status(host, &entry.key, &status).await;
            }
        }
    }
}

fn has_non_empty_field(value: &Value, field: &str) -> bool {
    match value.get(field) {
        Some(Value::String(text)) => !text.trim().is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
        Some(Value::Bool(flag)) => *flag,
        _ => false,
    }
}

fn status_has_inline_claim(value: &Value) -> bool {
    has_non_empty_field(value, "claim")
        || has_non_empty_field(value, "claim_id")
        || has_non_empty_field(value, "operation_id")
}

#[cfg(not(target_arch = "wasm32"))]
fn inbox_lock(session_id: &str) -> Arc<tokio::sync::Mutex<()>> {
    static LOCKS: OnceLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> = OnceLock::new();
    let map = LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(|error| error.into_inner());
    Arc::clone(
        guard
            .entry(session_id.to_owned())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
    )
}

pub(crate) async fn enqueue_steer<H: Host>(
    host: &H,
    request: &SteerReq,
) -> Result<usize, HostError> {
    #[cfg(not(target_arch = "wasm32"))]
    let _guard = inbox_lock(&request.session_id).lock_owned().await;
    let mut items = load_inbox(host, &request.session_id).await?;
    items.push(PreModelMessage {
        automation: request.automation.clone(),
        content: request.content.clone(),
        audio: request.audio.clone(),
        images: request.images.clone(),
        attachments: request.attachments.clone(),
        visible: request.visible,
        expire_on_compact: false,
        continuation: Default::default(),
    });
    let count = items.len();
    save_inbox(host, &request.session_id, &items).await?;
    Ok(count)
}

pub(crate) async fn take_next_steer<H: Host>(
    host: &H,
    session_id: &str,
) -> Result<Option<PreModelMessage>, HostError> {
    #[cfg(not(target_arch = "wasm32"))]
    let _guard = inbox_lock(session_id).lock_owned().await;
    let mut items = load_inbox(host, session_id).await?;
    if items.is_empty() {
        return Ok(None);
    }
    let next = items.remove(0);
    if items.is_empty() {
        delete_key(host, INBOX_NS, session_id).await;
    } else {
        save_inbox(host, session_id, &items).await?;
    }
    Ok(Some(next))
}

pub(crate) async fn drain_steer<H: Host>(
    host: &H,
    session_id: &str,
) -> Result<Vec<PreModelMessage>, HostError> {
    #[cfg(not(target_arch = "wasm32"))]
    let _guard = inbox_lock(session_id).lock_owned().await;
    let items = load_inbox(host, session_id).await?;
    if !items.is_empty() {
        let req = KvDeleteReq {
            namespace: INBOX_NS.to_owned(),
            key: session_id.to_owned(),
        };
        let _ = call_void(host, services::STORAGE, "kv_delete", &req).await;
    }
    Ok(items)
}

pub(crate) async fn clear_steer<H: Host>(host: &H, session_id: &str) {
    #[cfg(not(target_arch = "wasm32"))]
    let _guard = inbox_lock(session_id).lock_owned().await;
    let req = KvDeleteReq {
        namespace: INBOX_NS.to_owned(),
        key: session_id.to_owned(),
    };
    let _ = call_void(host, services::STORAGE, "kv_delete", &req).await;
}

async fn load_inbox<H: Host>(
    host: &H,
    session_id: &str,
) -> Result<Vec<PreModelMessage>, HostError> {
    let req = KvGetReq {
        namespace: INBOX_NS.to_owned(),
        key: session_id.to_owned(),
    };
    let res: KvGetRes = call_json(host, services::STORAGE, "kv_get", &req).await?;
    match res.value {
        Some(value) => serde_json::from_value(value)
            .map_err(|error| HostError::new("inbox_decode", error.to_string())),
        None => Ok(Vec::new()),
    }
}

async fn save_inbox<H: Host>(
    host: &H,
    session_id: &str,
    items: &[PreModelMessage],
) -> Result<(), HostError> {
    let value = serde_json::to_value(items)
        .map_err(|error| HostError::new("inbox_encode", error.to_string()))?;
    let req = KvPutReq {
        namespace: INBOX_NS.to_owned(),
        key: session_id.to_owned(),
        value,
    };
    call_void(host, services::STORAGE, "kv_put", &req).await
}

const PAUSE_NS: &str = "loop_pause";

#[derive(Serialize, Deserialize)]
pub(crate) struct PauseState {
    update_id: String,
    reason: String,
}

pub(crate) async fn pause_for_update(
    host: &impl Host,
    session: &str,
    update_id: String,
) -> Result<(), HostError> {
    let state = PauseState {
        update_id,
        reason: "paused_for_update".into(),
    };
    let request = KvPutReq {
        namespace: PAUSE_NS.into(),
        key: session.into(),
        value: crate::host::encode(&state)?,
    };
    call_void(host, services::STORAGE, "kv_put", &request).await
}

pub(crate) async fn clear_pause(host: &impl Host, session: &str) -> Result<(), HostError> {
    let request = KvDeleteReq {
        namespace: PAUSE_NS.into(),
        key: session.into(),
    };
    call_void(host, services::STORAGE, "kv_delete", &request).await
}

pub(crate) async fn is_pause_requested(host: &impl Host, session: &str) -> Result<bool, HostError> {
    let request = KvGetReq {
        namespace: PAUSE_NS.into(),
        key: session.into(),
    };
    let response: KvGetRes = call_json(host, services::STORAGE, "kv_get", &request).await?;
    Ok(response.value.is_some())
}

pub(crate) async fn paused(host: &impl Host, session: &str) -> bool {
    load_status(host, session).await.paused_for_update
}

pub(crate) async fn mark_paused(
    host: &impl Host,
    checkpoint: &LoopCheckpoint,
) -> Result<(), HostError> {
    let session = &checkpoint.session_id;
    let status = LoopStatus {
        paused_for_update: true,
        external: matches!(
            checkpoint.phase,
            nacho_contracts::agent::LoopPhase::PendingExternal { .. }
        )
        .then_some(true),
        step: checkpoint.step,
        detail: Some("Paused for update — resuming automatically…".into()),
        owner: Some("loop".into()),
        ..Default::default()
    };
    let notice = json!({"kind":"notice","data":{"severity":"info","message":"Paused for runtime update — resuming automatically."}});
    append(host, session, "agent_activity", notice).await?;
    put_status(host, session, &status).await
}

#[cfg(not(target_os = "wasi"))]
use std::sync::atomic::{AtomicU64, Ordering};

use nacho_contracts::session::{SessionEvent, SessionMeta};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::fault::Fault;

pub const SESSIONS: &str = "sessions";
pub const CHECKPOINTS: &str = "checkpoints";

#[cfg(not(target_os = "wasi"))]
static LAST_TIMESTAMP_MS: AtomicU64 = AtomicU64::new(0);

pub fn decode<T: DeserializeOwned>(body: &[u8]) -> Result<T, Fault> {
    if body.is_empty() {
        Ok(serde_json::from_value(Value::Null)?)
    } else {
        Ok(serde_json::from_slice(body)?)
    }
}

pub fn extract_target_session(body: &[u8]) -> Option<String> {
    #[derive(serde::Deserialize)]
    struct Target<'a> {
        #[serde(borrow)]
        session_id: Option<std::borrow::Cow<'a, str>>,
        #[serde(borrow)]
        id: Option<std::borrow::Cow<'a, str>>,
        #[serde(borrow)]
        new_session_id: Option<std::borrow::Cow<'a, str>>,
    }
    let parsed: Target<'_> = serde_json::from_slice(body).ok()?;
    parsed
        .session_id
        .or(parsed.id)
        .or(parsed.new_session_id)
        .map(std::borrow::Cow::into_owned)
}

pub fn encode<T: Serialize>(value: &T) -> Result<Value, Fault> {
    Ok(serde_json::to_value(value)?)
}

pub fn stream(session_id: &str) -> String {
    format!("session:{session_id}")
}

pub fn event_record(kind: &str, payload: &Value) -> Value {
    serde_json::json!({ "kind": kind, "payload": payload })
}

pub fn event_record_owned(kind: &str, payload: Value) -> Value {
    serde_json::json!({ "kind": kind, "payload": payload })
}

pub fn event_from_record(seq: u64, session_id: &str, record: &Value) -> SessionEvent {
    SessionEvent {
        seq,
        session_id: session_id.to_owned(),
        kind: record
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        payload: record.get("payload").cloned().unwrap_or(Value::Null),
    }
}

pub fn event_from_record_owned(seq: u64, session_id: &str, mut record: Value) -> SessionEvent {
    let kind = record
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let payload = record
        .get_mut("payload")
        .map(Value::take)
        .unwrap_or(Value::Null);
    SessionEvent {
        seq,
        session_id: session_id.to_owned(),
        kind,
        payload,
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) fn wall_clock_ms() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| u64::try_from(duration.as_millis()).ok())
        .unwrap_or(0)
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) fn wall_clock_ms() -> u64 {
    js_sys::Date::now().max(0.0) as u64
}

#[cfg(not(target_os = "wasi"))]
pub fn next_timestamp_ms() -> u64 {
    let wall = wall_clock_ms();
    let mut current = LAST_TIMESTAMP_MS.load(Ordering::Relaxed);
    loop {
        let next = wall.max(current.saturating_add(1));
        match LAST_TIMESTAMP_MS.compare_exchange_weak(
            current,
            next,
            Ordering::AcqRel,
            Ordering::Relaxed,
        ) {
            Ok(_) => return next,
            Err(observed) => current = observed,
        }
    }
}

#[cfg(target_os = "wasi")]
pub fn next_timestamp_ms() -> u64 {
    let now = wall_clock_ms();
    nacho_sdk::ephemeral::Ephemeral("session_log_clock")
        .increment("timestamp", now)
        .unwrap_or(now)
}

pub fn sorted(mut sessions: Vec<SessionMeta>) -> Vec<SessionMeta> {
    sessions.sort_by(|left, right| {
        right
            .sort_timestamp_ms()
            .cmp(&left.sort_timestamp_ms())
            .then_with(|| right.created_at_ms.cmp(&left.created_at_ms))
            .then_with(|| right.id.cmp(&left.id))
    });
    sessions
}
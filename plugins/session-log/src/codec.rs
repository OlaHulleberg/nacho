use nacho_contracts::session::{SessionEvent, SessionMeta};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::fault::Fault;

pub const SESSIONS: &str = "sessions";
pub const CHECKPOINTS: &str = "checkpoints";

pub fn decode<T: DeserializeOwned>(body: &[u8]) -> Result<T, Fault> {
    let value = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(body)?
    };
    Ok(serde_json::from_value(value)?)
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

pub fn sorted(mut sessions: Vec<SessionMeta>) -> Vec<SessionMeta> {
    sessions.sort_by(|left, right| left.id.cmp(&right.id));
    sessions
}
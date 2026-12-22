#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

use serde_json::{Value, json};

pub(crate) const TOPIC: &str = "loop.approval.resume";
pub(crate) const FOLLOWUP_TOPIC: &str = "loop.followup.resume";
pub(crate) const EXTERNAL_RECOVERY_TOPIC: &str = "loop.external.recovery";
pub(crate) const OWNER: &str = "nacho.durable-loop";
const RECOVERY_KEY: &str = "nacho_recovery";
const METHOD_KEY: &str = "nacho_method";
const FOLLOWUP_METHOD: &str = "run_followups";
const WATCHDOG_DELAY_MS: u64 = 15_000;
const BUSY_RETRY_MS: u64 = 1_000;

pub(crate) fn is_resume_timer(topic: &str) -> bool {
    topic == TOPIC || topic == FOLLOWUP_TOPIC || topic == EXTERNAL_RECOVERY_TOPIC
}

pub(crate) fn is_recovery(payload: &Value) -> bool {
    payload.get(RECOVERY_KEY).and_then(Value::as_bool) == Some(true)
}

pub(crate) fn session_id(payload: &Value) -> Option<String> {
    payload
        .get("session_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
}

pub(crate) fn intent_payload(payload: &Value) -> Option<Value> {
    let session_id = session_id(payload)?;
    let mut value = serde_json::Map::new();
    value.insert("session_id".to_owned(), Value::String(session_id));
    if let Some(step_budget) = payload.get("step_budget")
        && !step_budget.is_null()
    {
        value.insert("step_budget".to_owned(), step_budget.clone());
    }
    if payload.get(METHOD_KEY).and_then(Value::as_str) == Some(FOLLOWUP_METHOD) {
        value.insert(
            METHOD_KEY.to_owned(),
            Value::String(FOLLOWUP_METHOD.to_owned()),
        );
    }
    Some(Value::Object(value))
}

pub(crate) fn intent_for_timer(topic: &str, payload: &Value) -> Option<Value> {
    let mut intent = intent_payload(payload)?;
    if topic == FOLLOWUP_TOPIC
        && let Some(object) = intent.as_object_mut()
    {
        object.insert(
            METHOD_KEY.to_owned(),
            Value::String(FOLLOWUP_METHOD.to_owned()),
        );
    }
    Some(intent)
}

pub(crate) fn resume_method(payload: &Value) -> &'static str {
    if payload.get(METHOD_KEY).and_then(Value::as_str) == Some(FOLLOWUP_METHOD) {
        FOLLOWUP_METHOD
    } else {
        "resume"
    }
}

pub(crate) fn turn_payload(payload: &Value) -> Value {
    let mut value = payload.clone();
    if let Some(object) = value.as_object_mut() {
        object.remove(METHOD_KEY);
    }
    value
}

pub(crate) fn watchdog_payload(intent: &Value) -> Value {
    let mut value = intent.clone();
    if let Some(object) = value.as_object_mut() {
        object.insert(RECOVERY_KEY.to_owned(), json!(true));
    }
    value
}

pub(crate) fn watchdog_delay_ms() -> u64 {
    WATCHDOG_DELAY_MS
}

pub(crate) fn busy_retry_delay_ms() -> u64 {
    BUSY_RETRY_MS
}

pub(crate) fn watchdog_timer_id(session_id: &str) -> String {
    format!("approval-resume-watchdog:{session_id}")
}

pub(crate) fn retry_timer_id(session_id: &str) -> String {
    format!("approval-resume:{session_id}")
}

pub(crate) fn is_busy_error(error: &nacho_kernel::KernelError) -> bool {
    matches!(
        error,
        nacho_kernel::KernelError::Plugin { code, .. } if code == "turn_busy"
    )
}

#[cfg(target_arch = "wasm32")]
fn storage_error() -> nacho_kernel::KernelError {
    nacho_kernel::KernelError::plugin("approval_resume", "Approval resume storage failed.")
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn ensure_table(sql: &worker::SqlStorage) -> Result<(), nacho_kernel::KernelError> {
    sql.exec(
        "CREATE TABLE IF NOT EXISTS approval_resume_intents (session_id TEXT PRIMARY KEY, payload TEXT NOT NULL, created_at_ms INTEGER NOT NULL)",
        Vec::new(),
    )
    .map_err(|_| storage_error())?;
    Ok(())
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn save_intent(
    sql: &worker::SqlStorage,
    session_id: &str,
    payload: &Value,
    now: i64,
) -> Result<(), nacho_kernel::KernelError> {
    ensure_table(sql)?;
    let text = serde_json::to_string(payload)
        .map_err(|_| nacho_kernel::KernelError::plugin("approval_resume", "Invalid resume intent."))?;
    sql.exec(
        "INSERT INTO approval_resume_intents(session_id,payload,created_at_ms) VALUES(?,?,?) ON CONFLICT(session_id) DO UPDATE SET payload=excluded.payload",
        vec![session_id.into(), text.into(), now.into()],
    )
    .map_err(|_| storage_error())?;
    Ok(())
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn remove_intent(sql: &worker::SqlStorage, session_id: &str) {
    let _ = sql.exec(
        "DELETE FROM approval_resume_intents WHERE session_id=?",
        vec![session_id.into()],
    );
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn load_intents(
    sql: &worker::SqlStorage,
) -> Result<Vec<(String, Value)>, nacho_kernel::KernelError> {
    ensure_table(sql)?;
    let rows: Vec<Value> = sql
        .exec(
            "SELECT session_id,payload FROM approval_resume_intents ORDER BY created_at_ms ASC",
            Vec::new(),
        )
        .and_then(|cursor| cursor.to_array())
        .map_err(|_| storage_error())?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let Some(id) = row["session_id"].as_str() else {
            continue;
        };
        let Some(raw) = row["payload"].as_str() else {
            continue;
        };
        if let Ok(value) = serde_json::from_str::<Value>(raw) {
            out.push((id.to_owned(), value));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn resume_payloads_are_sanitized_and_marked_for_watchdog_recovery() {
        let payload = json!({
            "session_id": "session-1",
            "step_budget": 3,
            "nacho_recovery": false,
            "extra": "ignored"
        });
        let intent = intent_payload(&payload).unwrap();
        assert_eq!(
            intent,
            json!({"session_id": "session-1", "step_budget": 3})
        );
        assert!(!is_recovery(&intent));
        let watchdog = watchdog_payload(&intent);
        assert!(is_recovery(&watchdog));
        assert_eq!(session_id(&watchdog).as_deref(), Some("session-1"));
        assert_eq!(intent_payload(&watchdog).unwrap(), intent);
        assert!(intent_payload(&json!({"session_id": " "})).is_none());
        assert_eq!(watchdog_delay_ms(), 15_000);
        assert_eq!(busy_retry_delay_ms(), 1_000);
    }

    #[test]
    fn busy_errors_are_distinguished_for_requeue() {
        let busy = nacho_kernel::KernelError::plugin(
            "turn_busy",
            "Another turn is already running on this thread.",
        );
        let other = nacho_kernel::KernelError::plugin("no_checkpoint", "missing");
        assert!(is_busy_error(&busy));
        assert!(!is_busy_error(&other));
    }
}

#[cfg(test)]
mod recovery_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn recovery_marker_is_only_added_by_watchdog_payload() {
        let original = json!({"session_id": "s", "nacho_recovery": false});
        assert!(!is_recovery(&original));
        let sanitized = intent_payload(&original).unwrap();
        let marked = watchdog_payload(&sanitized);
        assert!(is_recovery(&marked));
        assert_eq!(sanitized["nacho_recovery"], json!(null));
        assert!(is_resume_timer(TOPIC));
        assert!(is_resume_timer(FOLLOWUP_TOPIC));
        assert!(is_resume_timer(EXTERNAL_RECOVERY_TOPIC));
        assert!(!is_resume_timer("other"));
        let recovery_intent = intent_for_timer(
            EXTERNAL_RECOVERY_TOPIC,
            &json!({"session_id": "session-rec"}),
        )
        .unwrap();
        assert_eq!(resume_method(&recovery_intent), "resume");
        assert_eq!(
            turn_payload(&recovery_intent),
            json!({"session_id": "session-rec"})
        );
    }

    #[test]
    fn followup_timers_keep_their_loop_method_through_intents_and_retries() {
        let timer = json!({"session_id": "session-1", "step_budget": 2});
        let approval = intent_for_timer(TOPIC, &timer).unwrap();
        assert_eq!(resume_method(&approval), "resume");
        assert_eq!(
            turn_payload(&approval),
            json!({"session_id": "session-1", "step_budget": 2})
        );
        let followup = intent_for_timer(FOLLOWUP_TOPIC, &timer).unwrap();
        assert_eq!(resume_method(&followup), "run_followups");
        assert_eq!(turn_payload(&followup), timer);
        let retried = intent_payload(&followup).unwrap();
        assert_eq!(resume_method(&retried), "run_followups");
        let recovered = intent_payload(&watchdog_payload(&followup)).unwrap();
        assert_eq!(resume_method(&recovered), "run_followups");
    }
}

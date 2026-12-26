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
    let text = serde_json::to_string(payload).map_err(|_| {
        nacho_kernel::KernelError::plugin("approval_resume", "Invalid resume intent.")
    })?;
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

pub(crate) fn prepare_restart_status(status: &mut Value, method: &str) {
    status["running"] = json!(false);
    if method != "resume" || status["external"] != true {
        status["paused_for_update"] = json!(false);
    }
}

#[test]
fn only_external_resume_keeps_the_update_continuation_signal() {
    for (method, external, keep) in [
        ("run_followups", true, false),
        ("run_turn", false, false),
        ("resume", false, false),
        ("resume", true, true),
    ] {
        let mut status = json!({"running":true,"paused_for_update":true,"external":external});
        prepare_restart_status(&mut status, method);
        assert_eq!(status["running"], false);
        assert_eq!(status["paused_for_update"], keep);
    }
    let mut restart = json!({"running":true,"external":true});
    prepare_restart_status(&mut restart, "resume");
    assert_ne!(restart["paused_for_update"], true);
}

pub(crate) fn restart_method(intent: &Value, current_turn: u64) -> &'static str {
    match intent["method"].as_str() {
        Some("run_turn") if intent["turn_id"].as_u64() == Some(current_turn) => "run_turn",
        Some("run_followups") => "run_followups",
        _ => "resume",
    }
}
#[cfg(test)]
#[test]
fn launch_replays_until_first_checkpoint_then_resumes() {
    let row = json!({"method":"run_turn","turn_id":42,"payload":{"prompt":"start"}});
    for phase in ["pausing", "updating"] {
        let mut stored = row.clone();
        stored["phase"] = json!(phase);
        let restored: Value = serde_json::from_str(&stored.to_string()).unwrap();
        assert_eq!(restart_method(&restored, 42), "run_turn");
        assert_eq!(restored["payload"]["prompt"], "start");
        assert_eq!(restart_method(&restored, 43), "resume");
    }
}

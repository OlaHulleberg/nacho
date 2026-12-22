use nacho_contracts::session::{GetEventsRes, SessionEvent, SessionMeta};
use nacho_contracts::tools::TurnStatusRes;
use nacho_kernel::KernelError;
use serde_json::{Value, json};

use super::EventPoll;

const DEFAULT_LOG_LIMIT: usize = 512;
const MAX_LOG_LIMIT: usize = 4096;

pub(crate) trait FastSql {
    fn read_kv_json(&self, namespace: &str, key: &str) -> Result<Option<Value>, KernelError>;
    fn list_kv_json(&self, namespace: &str) -> Result<Vec<(String, Value)>, KernelError>;
    fn write_kv_json(&self, namespace: &str, key: &str, value: &Value) -> Result<(), KernelError>;
    fn read_logs_json(
        &self,
        stream: &str,
        after_seq: u64,
        limit: usize,
    ) -> Result<Vec<(u64, Value)>, KernelError>;
}

fn event_from_record(seq: u64, session_id: &str, record: &Value) -> SessionEvent {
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

fn read_events(
    sql: &impl FastSql,
    session_id: &str,
    after_seq: u64,
    limit: Option<usize>,
) -> Result<Vec<SessionEvent>, KernelError> {
    let stream = format!("session:{session_id}");
    let rows = match limit {
        Some(limit) => sql.read_logs_json(&stream, after_seq, limit.min(MAX_LOG_LIMIT))?,
        None => {
            let mut rows = Vec::new();
            let mut cursor = after_seq;
            loop {
                let page = sql.read_logs_json(&stream, cursor, DEFAULT_LOG_LIMIT)?;
                let Some(last) = page.last().map(|(seq, _)| *seq) else {
                    break;
                };
                let short = page.len() < DEFAULT_LOG_LIMIT;
                rows.extend(page);
                if short {
                    break;
                }
                cursor = last;
            }
            rows
        }
    };
    Ok(rows
        .into_iter()
        .map(|(seq, data)| event_from_record(seq, session_id, &data))
        .collect())
}

fn sort_sessions(sessions: &mut [SessionMeta]) {
    sessions.sort_by(|left, right| {
        right
            .sort_timestamp_ms()
            .cmp(&left.sort_timestamp_ms())
            .then_with(|| right.created_at_ms.cmp(&left.created_at_ms))
            .then_with(|| right.id.cmp(&left.id))
    });
}

pub(crate) fn events_page(
    sql: &impl FastSql,
    poll: EventPoll,
) -> Result<(u16, Value), KernelError> {
    if let Some(child_id) = poll.child {
        let meta = sql
            .read_kv_json("sessions", &child_id)?
            .map(serde_json::from_value::<SessionMeta>)
            .transpose()
            .map_err(|err| KernelError::Serialization(err.to_string()))?;
        if meta.is_none_or(|m| !m.is_subagent()) {
            return Ok((404, json!({"error": "unknown_child"})));
        }
        let events = read_events(sql, &child_id, poll.after_seq, poll.limit)?;
        let page = serde_json::to_value(GetEventsRes { events })
            .map_err(|err| KernelError::Serialization(err.to_string()))?;
        return Ok((200, page));
    }
    let events = read_events(sql, &poll.session_id, poll.after_seq, poll.limit)?;
    let full_page = poll.limit.is_some_and(|max| events.len() >= max);
    let mut page = serde_json::to_value(GetEventsRes { events })
        .map_err(|err| KernelError::Serialization(err.to_string()))?;
    if poll.may_have_children && !full_page {
        let mut children = sql
            .list_kv_json("sessions")?
            .into_iter()
            .map(|(_, val)| serde_json::from_value::<SessionMeta>(val))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|err| KernelError::Serialization(err.to_string()))?;
        children.retain(SessionMeta::is_subagent);
        sort_sessions(&mut children);
        if !children.is_empty() {
            page["children"] = json!(children);
        }
    }
    Ok((200, page))
}

pub(crate) fn idle_turn_status(
    sql: &impl FastSql,
    session_id: &str,
) -> Result<TurnStatusRes, KernelError> {
    let raw = sql.read_kv_json("loop_status", session_id)?;
    let running = raw
        .as_ref()
        .and_then(|v| v["running"].as_bool())
        .unwrap_or_default();
    let recovering = raw
        .as_ref()
        .and_then(|v| v["recovery_attempt"].as_u64())
        .is_some();
    let step = raw
        .as_ref()
        .and_then(|v| v["step"].as_u64())
        .unwrap_or_default() as u32;
    let stored_detail = raw
        .as_ref()
        .and_then(|v| v["detail"].as_str())
        .map(str::to_owned);
    let cancelled = sql.read_kv_json("loop_cancel", session_id)?.is_some();
    if running && recovering {
        let detail = if cancelled {
            Some("Stopping...".to_owned())
        } else {
            stored_detail
        };
        return Ok(TurnStatusRes {
            session_id: session_id.to_owned(),
            running: true,
            step,
            detail,
        });
    }
    if running {
        sql.write_kv_json(
            "loop_status",
            session_id,
            &json!({"running": false, "step": 0, "detail": Value::Null}),
        )?;
        return Ok(TurnStatusRes {
            session_id: session_id.to_owned(),
            running: false,
            step,
            detail: None,
        });
    }
    let detail = if cancelled {
        Some("Stopping...".to_owned())
    } else {
        stored_detail
    };
    Ok(TurnStatusRes {
        session_id: session_id.to_owned(),
        running: false,
        step,
        detail,
    })
}

#[cfg(target_arch = "wasm32")]
impl FastSql for worker::SqlStorage {
    fn read_kv_json(&self, namespace: &str, key: &str) -> Result<Option<Value>, KernelError> {
        crate::storage_do::read_kv(self, namespace, key)
    }

    fn list_kv_json(&self, namespace: &str) -> Result<Vec<(String, Value)>, KernelError> {
        #[derive(serde::Deserialize)]
        struct KvRow {
            key: String,
            value: String,
        }
        let rows: Vec<KvRow> = self
            .exec(
                "SELECT key, value FROM kv WHERE namespace = ? ORDER BY key",
                vec![namespace.into()],
            )
            .and_then(|cursor| cursor.to_array())
            .map_err(|err| KernelError::plugin("storage", err.to_string()))?;
        rows.into_iter()
            .map(|row| {
                let value = serde_json::from_str(&row.value)
                    .map_err(|err| KernelError::Serialization(err.to_string()))?;
                Ok((row.key, value))
            })
            .collect()
    }

    fn write_kv_json(&self, namespace: &str, key: &str, value: &Value) -> Result<(), KernelError> {
        crate::storage_do::write_rows(self, &[(namespace, key, value.clone())])
    }

    fn read_logs_json(
        &self,
        stream: &str,
        after_seq: u64,
        limit: usize,
    ) -> Result<Vec<(u64, Value)>, KernelError> {
        #[derive(serde::Deserialize)]
        struct LogRow {
            seq: i64,
            data: String,
        }
        let rows: Vec<LogRow> = self
            .exec(
                "SELECT seq, data FROM logs WHERE stream = ? AND seq > ? ORDER BY seq LIMIT ?",
                vec![stream.into(), (after_seq as i64).into(), (limit as i64).into()],
            )
            .and_then(|cursor| cursor.to_array())
            .map_err(|err| KernelError::plugin("storage", err.to_string()))?;
        rows.into_iter()
            .map(|row| {
                let data = serde_json::from_str(&row.data)
                    .map_err(|err| KernelError::Serialization(err.to_string()))?;
                Ok((row.seq as u64, data))
            })
            .collect()
    }
}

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

#[cfg(test)]
mod tests {
    use super::*;
    use nacho_contracts::session::{SessionKind, TitleSource};
    use rusqlite::{Connection, params};

    impl FastSql for Connection {
        fn read_kv_json(&self, namespace: &str, key: &str) -> Result<Option<Value>, KernelError> {
            let mut stmt = self
                .prepare("SELECT value FROM kv WHERE namespace = ?1 AND key = ?2 LIMIT 1")
                .map_err(|err| KernelError::plugin("storage", err.to_string()))?;
            let mut rows = stmt
                .query(params![namespace, key])
                .map_err(|err| KernelError::plugin("storage", err.to_string()))?;
            let Some(row) = rows
                .next()
                .map_err(|err| KernelError::plugin("storage", err.to_string()))?
            else {
                return Ok(None);
            };
            let text: String = row
                .get(0)
                .map_err(|err| KernelError::plugin("storage", err.to_string()))?;
            serde_json::from_str(&text)
                .map(Some)
                .map_err(|err| KernelError::Serialization(err.to_string()))
        }

        fn list_kv_json(&self, namespace: &str) -> Result<Vec<(String, Value)>, KernelError> {
            let mut stmt = self
                .prepare("SELECT key, value FROM kv WHERE namespace = ?1 ORDER BY key")
                .map_err(|err| KernelError::plugin("storage", err.to_string()))?;
            let rows = stmt
                .query_map(params![namespace], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(|err| KernelError::plugin("storage", err.to_string()))?;
            let mut out = Vec::new();
            for row in rows {
                let (key, text) =
                    row.map_err(|err| KernelError::plugin("storage", err.to_string()))?;
                let val = serde_json::from_str(&text)
                    .map_err(|err| KernelError::Serialization(err.to_string()))?;
                out.push((key, val));
            }
            Ok(out)
        }

        fn write_kv_json(
            &self,
            namespace: &str,
            key: &str,
            value: &Value,
        ) -> Result<(), KernelError> {
            let text = serde_json::to_string(value)
                .map_err(|err| KernelError::Serialization(err.to_string()))?;
            self.execute(
                "INSERT INTO kv (namespace, key, value) VALUES (?1, ?2, ?3) ON CONFLICT (namespace, key) DO UPDATE SET value = excluded.value",
                params![namespace, key, text],
            )
            .map_err(|err| KernelError::plugin("storage", err.to_string()))?;
            Ok(())
        }

        fn read_logs_json(
            &self,
            stream: &str,
            after_seq: u64,
            limit: usize,
        ) -> Result<Vec<(u64, Value)>, KernelError> {
            let mut stmt = self
                .prepare("SELECT seq, data FROM logs WHERE stream = ?1 AND seq > ?2 ORDER BY seq LIMIT ?3")
                .map_err(|err| KernelError::plugin("storage", err.to_string()))?;
            let rows = stmt
                .query_map(params![stream, after_seq as i64, limit as i64], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(|err| KernelError::plugin("storage", err.to_string()))?;
            let mut out = Vec::new();
            for row in rows {
                let (seq, text) =
                    row.map_err(|err| KernelError::plugin("storage", err.to_string()))?;
                let data = serde_json::from_str(&text)
                    .map_err(|err| KernelError::Serialization(err.to_string()))?;
                out.push((seq as u64, data));
            }
            Ok(out)
        }
    }

    fn has_other_sessions(conn: &Connection, session_id: &str) -> bool {
        conn.query_row(
            "SELECT 1 FROM kv WHERE namespace = 'sessions' AND key != ?1 LIMIT 1",
            params![session_id],
            |_| Ok(()),
        )
        .is_ok()
    }

    fn open_db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE kv (namespace TEXT NOT NULL, key TEXT NOT NULL, value TEXT NOT NULL, PRIMARY KEY (namespace, key));
             CREATE TABLE logs (stream TEXT NOT NULL, seq INTEGER NOT NULL, data TEXT NOT NULL, PRIMARY KEY (stream, seq));",
        )
        .unwrap();
        conn
    }

    fn meta(id: &str, kind: SessionKind, parent: Option<&str>, updated: u64) -> SessionMeta {
        SessionMeta {
            id: id.into(),
            title: id.into(),
            title_source: TitleSource::Seed,
            parent_session_id: parent.map(str::to_owned),
            forked_from_seq: None,
            kind,
            archived: false,
            created_at_ms: 1,
            updated_at_ms: updated,
        }
    }

    fn seeded_db() -> Connection {
        let db = open_db();
        db.write_kv_json("sessions", "root", &json!(meta("root", SessionKind::Thread, None, 10)))
            .unwrap();
        db.write_kv_json(
            "sessions",
            "sub-old",
            &json!(meta("sub-old", SessionKind::Subagent, Some("root"), 20)),
        )
        .unwrap();
        db.write_kv_json(
            "sessions",
            "sub-new",
            &json!(meta("sub-new", SessionKind::Subagent, Some("root"), 50)),
        )
        .unwrap();
        db.execute(
            "INSERT INTO logs (stream, seq, data) VALUES (?1, ?2, ?3), (?1, ?4, ?5), (?6, ?7, ?8)",
            params![
                "session:root",
                1_i64,
                json!({"kind":"user_message","payload":{"content":"hi"}}).to_string(),
                2_i64,
                json!({"kind":"assistant_message","payload":{"content":"yo"}}).to_string(),
                "session:sub-new",
                1_i64,
                json!({"kind":"message","payload":{"content":"child"}}).to_string(),
            ],
        )
        .unwrap();
        db
    }

    #[test]
    fn fast_sql_events_paginates_and_sorts_children() {
        let db = seeded_db();
        let (status, full) = events_page(
            &db,
            EventPoll {
                session_id: "root".into(),
                child: None,
                after_seq: 0,
                limit: Some(1),
                may_have_children: has_other_sessions(&db, "root"),
            },
        )
        .unwrap();
        assert_eq!(status, 200);
        assert_eq!(full["events"].as_array().unwrap().len(), 1);
        assert!(full.get("children").is_none());

        let (status, tail) = events_page(
            &db,
            EventPoll {
                session_id: "root".into(),
                child: None,
                after_seq: 1,
                limit: Some(256),
                may_have_children: has_other_sessions(&db, "root"),
            },
        )
        .unwrap();
        assert_eq!(status, 200);
        assert_eq!(tail["events"][0]["seq"], 2);
        assert_eq!(tail["events"][0]["kind"], "assistant_message");
        assert_eq!(tail["children"][0]["id"], "sub-new");
        assert_eq!(tail["children"][1]["id"], "sub-old");
    }

    #[test]
    fn fast_sql_child_events_checks_subagent_and_404() {
        let db = seeded_db();
        let (status, child) = events_page(
            &db,
            EventPoll {
                session_id: "root".into(),
                child: Some("sub-new".into()),
                after_seq: 0,
                limit: Some(10),
                may_have_children: false,
            },
        )
        .unwrap();
        assert_eq!(status, 200);
        assert_eq!(child["events"][0]["session_id"], "sub-new");

        let (status, err) = events_page(
            &db,
            EventPoll {
                session_id: "root".into(),
                child: Some("root".into()),
                after_seq: 0,
                limit: None,
                may_have_children: false,
            },
        )
        .unwrap();
        assert_eq!(status, 404);
        assert_eq!(err["error"], "unknown_child");
    }

    #[test]
    fn fast_sql_idle_turn_status_clears_stale_running_and_handles_cancel() {
        let db = open_db();
        let empty = idle_turn_status(&db, "s1").unwrap();
        assert!(!empty.running);
        assert_eq!(empty.step, 0);
        assert_eq!(empty.detail, None);

        db.write_kv_json(
            "loop_status",
            "s1",
            &json!({"running": true, "step": 4, "detail": "Thinking"}),
        )
        .unwrap();
        let cleared = idle_turn_status(&db, "s1").unwrap();
        assert!(!cleared.running);
        assert_eq!(cleared.step, 4);
        assert_eq!(cleared.detail, None);
        assert_eq!(
            db.read_kv_json("loop_status", "s1").unwrap().unwrap()["running"],
            false
        );

        db.write_kv_json("loop_cancel", "s1", &json!(true)).unwrap();
        let stopping = idle_turn_status(&db, "s1").unwrap();
        assert!(!stopping.running);
        assert_eq!(stopping.detail.as_deref(), Some("Stopping..."));
    }

    #[test]
    fn fast_sql_idle_turn_status_preserves_recovering_session() {
        let db = open_db();
        db.write_kv_json(
            "loop_status",
            "s2",
            &json!({
                "running": true,
                "external": true,
                "recovery_attempt": 2,
                "step": 1,
                "detail": "Reconnecting to agent (retry 2/4)..."
            }),
        )
        .unwrap();
        let recovering = idle_turn_status(&db, "s2").unwrap();
        assert!(recovering.running);
        assert_eq!(recovering.step, 1);
        assert_eq!(
            recovering.detail.as_deref(),
            Some("Reconnecting to agent (retry 2/4)...")
        );
        assert_eq!(
            db.read_kv_json("loop_status", "s2").unwrap().unwrap()["running"],
            true
        );

        db.write_kv_json("loop_cancel", "s2", &json!(true)).unwrap();
        let cancelling_recovery = idle_turn_status(&db, "s2").unwrap();
        assert!(cancelling_recovery.running);
        assert_eq!(cancelling_recovery.detail.as_deref(), Some("Stopping..."));
    }
}

use nacho_contracts::agent::{FollowUpItem, FollowUpListRes};
use nacho_contracts::session::SessionMeta;
use nacho_contracts::tools::TurnStatusRes;
use nacho_kernel::KernelError;
use serde::Deserialize;
use serde_json::{Value, json};

const MAX_ANCESTRY_DEPTH: usize = 16;

pub(crate) trait FastSql {
    fn read_kv_json(&self, namespace: &str, key: &str) -> Result<Option<Value>, KernelError>;
    fn list_kv_json(&self, namespace: &str) -> Result<Vec<(String, Value)>, KernelError>;
    fn write_kv_json(&self, namespace: &str, key: &str, value: &Value) -> Result<(), KernelError>;
}

pub(crate) fn is_descendant_subagent(
    sql: &impl FastSql,
    root: &str,
    child_id: &str,
) -> Result<bool, KernelError> {
    let mut current_id = child_id.to_owned();
    for _ in 0..MAX_ANCESTRY_DEPTH {
        let Some(meta) = sql
            .read_kv_json("sessions", &current_id)?
            .and_then(|v| serde_json::from_value::<SessionMeta>(v).ok())
        else {
            return Ok(false);
        };
        if !meta.is_subagent() {
            return Ok(false);
        }
        let Some(parent) = meta
            .parent_session_id
            .as_deref()
            .map(str::trim)
            .filter(|parent| !parent.is_empty() && *parent != current_id)
        else {
            return Ok(false);
        };
        if parent == root {
            return Ok(true);
        }
        current_id = parent.to_owned();
    }
    Ok(false)
}

pub(crate) fn followups_read(
    sql: &impl FastSql,
    session_id: &str,
) -> Result<FollowUpListRes, KernelError> {
    #[derive(Default, Deserialize)]
    struct StoredFollowUps {
        #[serde(default)]
        paused: bool,
        #[serde(default)]
        items: Vec<FollowUpItem>,
    }
    let stored = match sql.read_kv_json("loop_followups", session_id)? {
        Some(value) => serde_json::from_value::<StoredFollowUps>(value)
            .map_err(|err| KernelError::Serialization(err.to_string()))?,
        None => StoredFollowUps::default(),
    };
    let paused = !stored.items.is_empty() && stored.paused;
    Ok(FollowUpListRes {
        session_id: session_id.to_owned(),
        items: stored.items,
        paused,
    })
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
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    use super::*;

    #[derive(Default)]
    struct MemSql {
        kv: RefCell<BTreeMap<(String, String), Value>>,
    }

    impl MemSql {
        fn insert(&self, ns: &str, key: &str, val: Value) {
            self.kv
                .borrow_mut()
                .insert((ns.to_owned(), key.to_owned()), val);
        }
    }

    impl FastSql for MemSql {
        fn read_kv_json(&self, namespace: &str, key: &str) -> Result<Option<Value>, KernelError> {
            Ok(self
                .kv
                .borrow()
                .get(&(namespace.to_owned(), key.to_owned()))
                .cloned())
        }

        fn list_kv_json(&self, namespace: &str) -> Result<Vec<(String, Value)>, KernelError> {
            Ok(self
                .kv
                .borrow()
                .iter()
                .filter(|((ns, _), _)| ns == namespace)
                .map(|((_, k), v)| (k.clone(), v.clone()))
                .collect())
        }

        fn write_kv_json(
            &self,
            namespace: &str,
            key: &str,
            value: &Value,
        ) -> Result<(), KernelError> {
            self.insert(namespace, key, value.clone());
            Ok(())
        }
    }

    fn subagent(id: &str, parent: Option<&str>) -> Value {
        json!({
            "id": id,
            "title": "Sub",
            "created_at_ms": 1,
            "updated_at_ms": 1,
            "kind": "subagent",
            "parent_session_id": parent,
        })
    }

    #[test]
    fn is_descendant_subagent_validates_ancestry_and_rejects_cycles() {
        let sql = MemSql::default();
        sql.insert("sessions", "c1", subagent("c1", Some("root")));
        sql.insert("sessions", "c2", subagent("c2", Some("c1")));
        sql.insert("sessions", "other", subagent("other", Some("other-root")));
        sql.insert("sessions", "loop-a", subagent("loop-a", Some("loop-b")));
        sql.insert("sessions", "loop-b", subagent("loop-b", Some("loop-a")));
        sql.insert(
            "sessions",
            "top",
            json!({
                "id": "top",
                "title": "Top",
                "created_at_ms": 1,
                "updated_at_ms": 1,
            }),
        );

        assert!(is_descendant_subagent(&sql, "root", "c1").unwrap());
        assert!(is_descendant_subagent(&sql, "root", "c2").unwrap());
        assert!(!is_descendant_subagent(&sql, "root", "other").unwrap());
        assert!(!is_descendant_subagent(&sql, "root", "top").unwrap());
        assert!(!is_descendant_subagent(&sql, "root", "missing").unwrap());
        assert!(!is_descendant_subagent(&sql, "root", "loop-a").unwrap());
    }

    #[test]
    fn followups_read_clears_paused_when_empty_and_preserves_items() {
        let sql = MemSql::default();
        sql.insert(
            "loop_followups",
            "s1",
            json!({"paused": true, "items": []}),
        );
        let empty = followups_read(&sql, "s1").unwrap();
        assert!(!empty.paused);
        assert!(empty.items.is_empty());

        let missing = followups_read(&sql, "s2").unwrap();
        assert_eq!(missing.session_id, "s2");
        assert!(!missing.paused);
    }
}

use nacho_contracts::session::SessionMeta;
use nacho_contracts::tools::TurnStatusRes;
use nacho_kernel::KernelError;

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


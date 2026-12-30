use std::sync::Arc;

use serde_json::Value;

#[cfg(target_arch = "wasm32")]
use worker::SqlStorageValue as Param;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GitError {
    pub status: u16,
    pub code: &'static str,
    pub message: String,
}

impl GitError {
    pub(crate) fn new(status: u16, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
        }
    }

    pub(crate) fn bad_request(message: impl Into<String>) -> Self {
        Self::new(400, "invalid_request", message)
    }

    pub(crate) fn denied(message: impl Into<String>) -> Self {
        Self::new(403, "forbidden", message)
    }

    pub(crate) fn conflict(message: impl Into<String>) -> Self {
        Self::new(409, "conflict", message)
    }

    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    pub(crate) fn unavailable() -> Self {
        Self::new(502, "git_authority_unavailable", "Cloud Git authority is unavailable.")
    }
}

pub(crate) type Result<T> = std::result::Result<T, GitError>;

fn storage_failure() -> GitError {
    GitError::new(500, "git_storage", "Cloud Git storage is unavailable.")
}

#[cfg(target_arch = "wasm32")]
#[derive(Clone)]
pub(crate) struct Db {
    pub sql: worker::SqlStorage,
    raw: Option<Arc<worker::State>>,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone)]
pub(crate) struct Db {
    conn: Arc<std::sync::Mutex<rusqlite::Connection>>,
}

#[cfg(target_arch = "wasm32")]
impl Db {
    pub(crate) fn from_sql(sql: worker::SqlStorage) -> Self {
        Self { sql, raw: None }
    }

    pub(crate) fn from_state(state: &Arc<worker::State>) -> Self {
        Self {
            sql: state.storage().sql(),
            raw: Some(state.clone()),
        }
    }

    pub(crate) fn initialize(&self) -> Result<()> {
        self.sql
            .exec(include_str!("schema.sql"), Vec::new())
            .map_err(|_| storage_failure())?;
        self.migrate_invocations()
    }

    pub(crate) fn rows(&self, sql: &str, params: Vec<Param>) -> Result<Vec<Value>> {
        self.sql
            .exec(sql, params)
            .and_then(|cursor| cursor.to_array())
            .map_err(|_| storage_failure())
    }

    pub(crate) fn exec(&self, sql: &str, params: Vec<Param>) -> Result<()> {
        self.sql.exec(sql, params).map_err(|_| storage_failure())?;
        Ok(())
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Db {
    pub(crate) fn memory() -> Result<Self> {
        let conn = rusqlite::Connection::open_in_memory().map_err(|_| storage_failure())?;
        Ok(Self {
            conn: Arc::new(std::sync::Mutex::new(conn)),
        })
    }

    pub(crate) fn initialize(&self) -> Result<()> {
        let conn = self.conn.lock().map_err(|_| storage_failure())?;
        conn.execute_batch(include_str!("schema.sql"))
            .map_err(|_| storage_failure())?;
        drop(conn);
        self.migrate_invocations()
    }

    pub(crate) fn rows(&self, sql: &str, params: Vec<Value>) -> Result<Vec<Value>> {
        use rusqlite::{params_from_iter, types::Value as Bound};
        let values = bind_values(params);
        let conn = self.conn.lock().map_err(|_| storage_failure())?;
        let mut stmt = conn.prepare(sql).map_err(|_| storage_failure())?;
        let names: Vec<String> = stmt.column_names().map(str::to_owned).collect();
        let rows = stmt
            .query_map(params_from_iter(values), |row| {
                let mut item = serde_json::Map::new();
                for (index, name) in names.iter().enumerate() {
                    let value = match row.get::<_, Bound>(index)? {
                        Bound::Null => Value::Null,
                        Bound::Integer(number) => number.into(),
                        Bound::Text(text) => text.into(),
                        _ => Value::Null,
                    };
                    item.insert(name.clone(), value);
                }
                Ok(Value::Object(item))
            })
            .map_err(|_| storage_failure())?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|_| storage_failure())?);
        }
        Ok(out)
    }

    pub(crate) fn exec(&self, sql: &str, params: Vec<Value>) -> Result<()> {
        use rusqlite::params_from_iter;
        let values = bind_values(params);
        let conn = self.conn.lock().map_err(|_| storage_failure())?;
        conn.execute(sql, params_from_iter(values))
            .map_err(|_| storage_failure())?;
        Ok(())
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn bind_values(params: Vec<Value>) -> Vec<rusqlite::types::Value> {
    use rusqlite::types::Value as Bound;
    params
        .into_iter()
        .map(|param| match param {
            Value::Null => Bound::Null,
            Value::Number(number) => Bound::Integer(number.as_i64().unwrap_or_default()),
            Value::String(text) => Bound::Text(text),
            _ => Bound::Null,
        })
        .collect()
}

impl Db {
    pub(crate) fn transaction_value(
        &self,
        work: impl FnOnce(Db) -> Result<Value> + 'static,
    ) -> Result<Value> {
        #[cfg(target_arch = "wasm32")]
        {
            use wasm_bindgen::{JsCast, JsValue, closure::Closure};
            let Some(state) = self.raw.clone() else {
                return work(self.clone());
            };
            let db = self.clone();
            let transaction = Closure::once(move || {
                work(db)
                    .map(|value| value.to_string())
                    .map_err(|error| JsValue::from_f64(f64::from(error.status)))
            });
            let storage = state.as_raw().storage().map_err(|_| storage_failure())?;
            let method = js_sys::Reflect::get(&storage, &"transactionSync".into())
                .map_err(|_| storage_failure())?;
            let function = method.dyn_into::<js_sys::Function>().map_err(|_| storage_failure())?;
            let result = function.call1(&storage, transaction.as_ref()).map_err(|err| {
                match err.as_f64().map(|value| value as u16) {
                    Some(409) => GitError::conflict("Cloud Git permit state changed."),
                    Some(400) => GitError::bad_request("Invalid Cloud Git state change."),
                    Some(403) => GitError::denied("Cloud Git state change was denied."),
                    _ => storage_failure(),
                }
            })?;
            let text = result.as_string().ok_or_else(storage_failure)?;
            serde_json::from_str(&text).map_err(|_| storage_failure())
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            {
                let conn = self.conn.lock().map_err(|_| storage_failure())?;
                conn.execute_batch("BEGIN IMMEDIATE")
                    .map_err(|_| storage_failure())?;
            }
            let outcome = {
                let clone = self.clone();
                work(clone)
            };
            let conn = self.conn.lock().map_err(|_| storage_failure())?;
            match &outcome {
                Ok(_) => {
                    conn.execute_batch("COMMIT").map_err(|_| storage_failure())?;
                }
                Err(_) => {
                    let _ = conn.execute_batch("ROLLBACK");
                }
            }
            outcome
        }
    }

    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    pub(crate) fn purge_expired(&self, now: i64) -> Result<()> {
        self.exec(
            "DELETE FROM git_invocation WHERE invocation_id IN (SELECT invocation_id FROM git_invocation WHERE deadline_ms <= ? LIMIT 64)",
            vec![now.into()],
        )?;
        self.exec(
            "UPDATE git_permit SET state='expired', updated_at_ms=? WHERE permit_id IN (SELECT permit_id FROM git_permit WHERE state='issued' AND expires_at_ms <= ? LIMIT 64)",
            vec![now.into(), now.into()],
        )?;
        Ok(())
    }
}

impl Db {
    fn migrate_invocations(&self) -> Result<()> {
        let columns = self.rows("PRAGMA table_info(git_invocation)", vec![])?;
        if !columns.iter().any(|r| r["name"] == "zone_id") {
            self.exec(
                "ALTER TABLE git_invocation ADD COLUMN zone_id TEXT NOT NULL DEFAULT 'root'",
                vec![],
            )?;
        }
        for name in ["credential_generation", "policy_revision"] {
            if !columns.iter().any(|row| row["name"] == name) {
                self.exec(
                    &format!("ALTER TABLE git_invocation ADD COLUMN {name} INTEGER"),
                    vec![],
                )?;
            }
        }
        Ok(())
    }
}

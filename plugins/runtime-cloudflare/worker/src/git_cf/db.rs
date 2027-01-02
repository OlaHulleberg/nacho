use std::sync::Arc;

use serde_json::Value;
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

    pub(crate) fn unavailable() -> Self {
        Self::new(502, "git_authority_unavailable", "Cloud Git authority is unavailable.")
    }
}

pub(crate) type Result<T> = std::result::Result<T, GitError>;

fn storage_failure() -> GitError {
    GitError::new(500, "git_storage", "Cloud Git storage is unavailable.")
}

#[derive(Clone)]
pub(crate) struct Db {
    pub sql: worker::SqlStorage,
    raw: Option<Arc<worker::State>>,
}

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

    pub(crate) fn transaction_value(
        &self,
        work: impl FnOnce(Db) -> Result<Value> + 'static,
    ) -> Result<Value> {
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

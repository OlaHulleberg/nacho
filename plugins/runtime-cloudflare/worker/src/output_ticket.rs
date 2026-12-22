use std::sync::{Arc, OnceLock};

use nacho_kernel::KernelError;
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use worker::{Request, Response, SqlStorage, State};

use crate::worker_app::{json_response, worker_failure};

const TTL_MS: f64 = 10.0 * 60_000.0;
const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS output_tickets (digest TEXT PRIMARY KEY, expires REAL NOT NULL, grant_json TEXT NOT NULL)";

pub(super) struct Tickets {
    sql: SqlStorage,
    owner: String,
    origin: Arc<OnceLock<String>>,
}

#[derive(Deserialize)]
struct Row {
    grant_json: String,
}

fn digest(token: &str) -> String {
    crate::storage_do::hex_lower(Sha256::digest(token.as_bytes()))
}

pub(super) fn nonce() -> Result<String, KernelError> {
    let mut random = [0u8; 32];
    getrandom::fill(&mut random)
        .map_err(|_| KernelError::plugin("unavailable", "Cannot issue file capability"))?;
    Ok(crate::storage_do::hex_lower(random))
}

impl Tickets {
    pub(super) fn new(state: &State, origin: Arc<OnceLock<String>>) -> Self {
        Self {
            sql: state.storage().sql(),
            owner: state.id().to_string(),
            origin,
        }
    }

    pub(super) fn prefix(&self) -> String {
        format!("nacho/outputs/v1/{}/", self.owner)
    }

    pub(super) fn issue(&self, grant: Value) -> Result<(String, String), KernelError> {
        let origin = self.origin.get().ok_or_else(|| {
            KernelError::plugin("unavailable", "No authenticated file transfer origin")
        })?;
        let token = nonce()?;
        let now = js_sys::Date::now();
        let expires = grant["expires_at_ms"]
            .as_f64()
            .unwrap_or(f64::MAX)
            .min(now + TTL_MS);
        if expires <= now {
            return Err(KernelError::plugin(
                "file_expired",
                "Attachment has expired",
            ));
        }
        self.sql.exec(SCHEMA, vec![]).map_err(worker_failure)?;
        self.sql
            .exec(
                "DELETE FROM output_tickets WHERE expires <= ?",
                vec![now.into()],
            )
            .map_err(worker_failure)?;
        self.sql
            .exec(
                "INSERT INTO output_tickets(digest,expires,grant_json) VALUES(?,?,?)",
                vec![
                    digest(&token).into(),
                    expires.into(),
                    grant.to_string().into(),
                ],
            )
            .map_err(worker_failure)?;
        Ok((format!("{origin}/attachments/v1/{}", self.owner), token))
    }

    pub(super) fn revoke(&self, token: &str) {
        let _ = self.sql.exec(
            "DELETE FROM output_tickets WHERE digest = ?",
            vec![digest(token).into()],
        );
    }
}

pub(super) fn resolve(state: &State, req: &Request) -> Result<Response, KernelError> {
    let token = req
        .headers()
        .get("x-output-ticket")
        .map_err(worker_failure)?
        .unwrap_or_default();
    if token.len() != 64 || req.method().as_ref() != "POST" {
        return json_response(&Value::Null, 404);
    }
    let sql = state.storage().sql();
    let rows: Vec<Row> = sql
        .exec(
            "SELECT grant_json FROM output_tickets WHERE digest=? AND expires>?",
            vec![digest(&token).into(), js_sys::Date::now().into()],
        )
        .and_then(|cursor| cursor.to_array())
        .map_err(worker_failure)?;
    let Some(row) = rows.first() else {
        return json_response(&Value::Null, 404);
    };
    let grant: Value = serde_json::from_str(&row.grant_json)
        .map_err(|_| KernelError::plugin("unavailable", "Invalid transfer grant"))?;
    json_response(&grant, 200)
}

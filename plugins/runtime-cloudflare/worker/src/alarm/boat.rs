use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_kernel::KernelError;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use worker::Storage;

use super::schedule::Grant;
use super::{failure, now, storage_error};
use crate::http_cf::CfHttpPlugin;

#[derive(Deserialize)]
pub(super) struct Connection {
    #[serde(default = "default_base")]
    pub api_base: String,
    api_key: String,
    org: Option<String>,
}

fn default_base() -> String {
    "https://boat.dev/api/v1".into()
}

#[derive(Deserialize)]
struct Row {
    value: String,
}

pub(super) fn read(storage: &Storage, namespace: &str, key: &str) -> Result<Value, KernelError> {
    let rows: Vec<Row> = storage
        .sql()
        .exec(
            "SELECT value FROM kv WHERE namespace = ? AND key = ?",
            vec![namespace.into(), key.into()],
        )
        .and_then(|cursor| cursor.to_array())
        .map_err(storage_error)?;
    match rows.first() {
        Some(row) => serde_json::from_str(&row.value).map_err(|_| failure("Invalid binding")),
        None => Ok(Value::Null),
    }
}

impl Connection {
    pub fn load(storage: &Storage, env: &worker::Env, shared: bool) -> Result<Self, KernelError> {
        let mut cfg = if shared {
            read(storage, "acp_host_boat", "config")?
        } else {
            Value::Null
        };
        if cfg["api_key"]
            .as_str()
            .is_none_or(|key| key.trim().is_empty())
        {
            let saved = read(storage, "sandbox_boat", "config")?;
            cfg = crate::pool::connection(env, (!saved.is_null()).then_some(saved))
                .unwrap_or_default();
        }
        serde_json::from_value(cfg).map_err(|_| failure("Missing VM connection"))
    }

    pub fn scope(&self) -> String {
        let mut digest = Sha256::new();
        digest.update(self.api_base.trim_end_matches('/'));
        digest.update([0]);
        digest.update(self.org.as_deref().unwrap_or_default().trim());
        digest.update([0]);
        digest.update(self.api_key.trim());
        format!("{:x}", digest.finalize())
    }

    pub async fn stop(&self, vm: &str) -> Result<HttpResponse, KernelError> {
        self.send("POST", &format!("{vm}/stop"), json!({})).await
    }

    async fn send(
        &self,
        method: &str,
        path: &str,
        body: Value,
    ) -> Result<HttpResponse, KernelError> {
        let url = format!("{}/sandboxes/{path}", self.api_base.trim_end_matches('/'));
        let mut req = HttpRequest {
            method: method.to_owned(),
            url,
            body: Some(body.to_string()),
            headers: Default::default(),
            timeout_ms: Some(10_000),
        };
        req.headers.insert(
            "authorization".into(),
            format!("Bearer {}", self.api_key.trim()),
        );
        req.headers
            .insert("content-type".into(), "application/json".into());
        if let Some(org) = self.org.as_deref().filter(|s| !s.trim().is_empty()) {
            req.headers.insert("x-boat-org".into(), org.trim().into());
        }
        CfHttpPlugin::request(req).await
    }

    pub async fn renew(&self, vm: &str) -> Result<Grant, KernelError> {
        let response = self
            .send("PATCH", vm, json!({"ttlSeconds": 300, "extendOnly": true}))
            .await?;
        if !(200..300).contains(&response.status) {
            return Err(failure("VM renewal denied"));
        }
        let value: Value =
            serde_json::from_str(&response.body).map_err(|_| failure("Invalid VM grant"))?;
        let record = value.get("sandbox").unwrap_or(&value);
        if record["id"].as_str().is_some_and(|id| id != vm)
            || record["state"]
                .as_str()
                .is_some_and(|state| !matches!(state, "ready" | "running" | "idle" | "provisioned"))
        {
            return Err(failure("VM identity or state changed"));
        }
        let archive_after = record
            .get("archiveAfter")
            .or_else(|| value.get("archiveAfter"))
            .and_then(Value::as_str)
            .ok_or_else(|| failure("Missing VM archive deadline"))?;
        let expires = js_sys::Date::parse(archive_after) as u64;
        if expires <= now() {
            return Err(failure("Expired VM grant"));
        }
        Ok(Grant {
            archive_after: archive_after.to_owned(),
            expires,
        })
    }
}

use nacho_boat_client::lease::{is_active_state, is_waking_state};
use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_kernel::KernelError;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use worker::Storage;

use super::schedule::Grant;
use super::{failure, now};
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

pub(super) fn read(storage: &Storage, namespace: &str, key: &str) -> Result<Value, KernelError> {
    Ok(crate::storage_do::read_kv(&storage.sql(), namespace, key)?.unwrap_or(Value::Null))
}

const ACTIVE_RENEW_TTL_SECS: u64 = 900;
use nacho_boat_client::host::{Host, HostError, HostFuture, decode, encode};
struct CfHost;

impl Host for CfHost {
    fn call<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        Box::pin(async move {
            let response = CfHttpPlugin::request(decode(input)?)
                .await
                .map_err(|e| HostError::new("http_transport", e.to_string()))?;
            encode(&response)
        })
    }
    fn emit<'a>(&'a self, _: &'a str, _: Value) -> HostFuture<'a, Result<(), HostError>> {
        Box::pin(async { Ok(()) })
    }
}

fn parse_grant(vm: &str, response: &HttpResponse) -> Result<Grant, KernelError> {
    if !(200..300).contains(&response.status) {
        return Err(failure(&format!(
            "VM renewal denied (HTTP {})",
            response.status
        )));
    }
    let value: Value =
        serde_json::from_str(&response.body).map_err(|_| failure("Invalid VM grant"))?;
    let record = value.get("sandbox").unwrap_or(&value);
    let state = record["state"].as_str().unwrap_or_default();
    if record["id"].as_str().is_some_and(|id| id != vm)
        || (!state.is_empty() && !is_active_state(state) && !is_waking_state(state))
    {
        return Err(failure("VM identity or state changed"));
    }
    let archive_field = record
        .get("archiveAfter")
        .or_else(|| value.get("archiveAfter"));
    match archive_field {
        Some(Value::String(raw)) if !raw.trim().is_empty() => {
            let expires = js_sys::Date::parse(raw) as u64;
            if expires <= now() {
                return Err(failure("Expired VM grant"));
            }
            Ok(Grant {
                archive_after: raw.to_owned(),
                expires,
            })
        }
        Some(Value::Null) | None => Ok(Grant {
            archive_after: String::new(),
            expires: now().saturating_add(ACTIVE_RENEW_TTL_SECS * 1_000),
        }),
        _ => Err(failure("Invalid VM archive deadline")),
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
        hex_lower(digest.finalize())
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
        use nacho_boat_client::http::{RetryMode, request_with_retry};
        request_with_retry(&CfHost, &req, RetryMode::Transient)
            .await
            .map_err(|e| failure(&e.message))
    }

    pub async fn renew(&self, vm: &str) -> Result<Grant, KernelError> {
        let body = json!({"ttlSeconds": ACTIVE_RENEW_TTL_SECS, "extendOnly": true});
        let response = self.send("PATCH", vm, body).await?;
        parse_grant(vm, &response)
    }
}

fn hex_lower(bytes: impl AsRef<[u8]>) -> String {
    use std::fmt::Write as _;
    let bytes = bytes.as_ref();
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

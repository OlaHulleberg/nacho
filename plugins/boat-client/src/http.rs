use crate::{
    Connection,
    host::{Host, HostError, call_json},
};
use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::services;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub const DEFAULT_BOAT_TIMEOUT_MS: u64 = 30_000;

pub struct BoatCall<'a> {
    pub method: &'a str,
    pub path: &'a str,
    pub body: Option<Value>,
    pub idem_key: Option<&'a str>,
    pub timeout_ms: Option<u64>,
}

pub async fn request_json<H, T>(
    host: &H,
    cfg: &Connection,
    call: BoatCall<'_>,
) -> Result<T, HostError>
where
    H: Host,
    T: DeserializeOwned,
{
    let resp = send_raw(host, cfg, call).await?;
    if !(200..300).contains(&resp.status) {
        return Err(map_http_error(resp.status, &resp.body));
    }
    serde_json::from_str(&resp.body).map_err(|err| HostError::new("boat_decode", err.to_string()))
}

pub async fn send_raw<H: Host>(
    host: &H,
    cfg: &Connection,
    call: BoatCall<'_>,
) -> Result<HttpResponse, HostError> {
    send_with_confirmation(host, cfg, call, None).await
}

pub(crate) async fn send_with_confirmation<H: Host>(
    host: &H,
    cfg: &Connection,
    call: BoatCall<'_>,
    confirm: Option<&str>,
) -> Result<HttpResponse, HostError> {
    let url = format!("{}{}", cfg.api_base.trim_end_matches('/'), call.path);
    let mut headers = BTreeMap::new();
    headers.insert(
        "authorization".to_owned(),
        format!("Bearer {}", cfg.api_key.trim()),
    );
    headers.insert("accept".to_owned(), "application/json".to_owned());
    if let Some(org) = cfg.org.as_deref().filter(|s| !s.trim().is_empty()) {
        headers.insert("x-boat-org".to_owned(), org.trim().to_owned());
    }
    if let Some(key) = call.idem_key {
        headers.insert("idempotency-key".to_owned(), key.to_owned());
    }
    if let Some(id) = confirm {
        headers.insert("x-ascii-confirm-delete".into(), id.into());
    }
    let body_str = match call.body {
        Some(value) => {
            headers.insert("content-type".to_owned(), "application/json".to_owned());
            Some(
                serde_json::to_string(&value)
                    .map_err(|err| HostError::new("serialize", err.to_string()))?,
            )
        }
        None => None,
    };
    let req = HttpRequest {
        method: call.method.to_owned(),
        url,
        headers,
        body: body_str,
        timeout_ms: call.timeout_ms,
    };
    call_json(host, services::HTTP, "request", &req).await
}

pub fn map_http_error(status: u16, body: &str) -> HostError {
    let parsed = serde_json::from_str::<Value>(body).unwrap_or_default();
    let snippet: String = parsed["message"]
        .as_str()
        .unwrap_or(body)
        .trim()
        .chars()
        .take(240)
        .collect();
    let code = match status {
        _ if status == 504 || parsed["code"] == "sandbox_unresponsive" => {
            "boat_sandbox_unresponsive"
        }
        401 | 403 => "sandbox_unconfigured",
        402 => "sandbox_quota_exhausted",
        429 => "sandbox_rate_limited",
        502..=504 => "sandbox_unavailable",
        _ => "boat_http",
    };
    let msg = if snippet.is_empty() {
        format!("Boat API returned HTTP {status}")
    } else {
        format!("Boat API HTTP {status}: {snippet}")
    };
    HostError::new(code, msg)
}

pub fn percent_encode(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

pub async fn boat_json<H: Host>(
    host: &H,
    cfg: &Connection,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> Result<Value, HostError> {
    request_json(
        host,
        cfg,
        BoatCall {
            method,
            path,
            body,
            idem_key: None,
            timeout_ms: Some(DEFAULT_BOAT_TIMEOUT_MS),
        },
    )
    .await
}

pub async fn resume_sandbox<H: Host>(
    host: &H,
    cfg: &Connection,
    id: &str,
    machine: &str,
    ttl: u64,
) -> Result<(), HostError> {
    let path = format!("/sandboxes/{id}/resume");
    let res = boat_json(
        host,
        cfg,
        "POST",
        &path,
        Some(json!({"type":machine,"ttlSeconds":ttl.max(1)})),
    )
    .await?;
    if let Some(other) = res["sandbox"].get("id")
        && other != id
    {
        return Err(HostError::new(
            "boat_ownership",
            "Resume response for another sandbox",
        ));
    }
    Ok(())
}

pub async fn stop_sandbox<H: Host>(host: &H, cfg: &Connection, id: &str) -> Result<(), HostError> {
    boat_json(
        host,
        cfg,
        "POST",
        &format!("/sandboxes/{id}/stop"),
        Some(json!({})),
    )
    .await?;
    Ok(())
}

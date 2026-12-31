use crate::{
    Connection,
    host::{Host, HostError, call_json},
    lease::{SandboxRecord, parse_sandbox_record},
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
    let mode = if call.method == "POST" && call.path.ends_with("/commands") {
        RetryMode::None
    } else {
        RetryMode::Transient
    };
    request_with_retry(host, &req, mode).await
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum RetryMode {
    None,
    Transient,
}

fn stopping(body: &str) -> bool {
    let lower = body.to_ascii_lowercase();
    !lower.contains("does not fit")
        && !lower.contains("vm is in use")
        && ["stopping", "archiv", "resuming"]
            .iter()
            .any(|s| lower.contains(s))
}

fn starting(body: &str) -> bool {
    let lower = body.to_ascii_lowercase();
    !lower.contains("does not fit")
        && !lower.contains("vm is in use")
        && [
            "still starting",
            "cloning",
            "provisioning",
            "provisioned",
            "booting",
            "creating",
            "starting",
            "pending",
        ]
        .iter()
        .any(|s| lower.contains(s))
}

fn transient(res: &Result<HttpResponse, HostError>) -> bool {
    match res {
        Ok(r) if r.status == 409 => stopping(&r.body) || starting(&r.body),
        Ok(r) => matches!(r.status, 429 | 504 | 520..=524),
        Err(e) => is_transport_error(&e.code),
    }
}

pub fn is_transport_error(code: &str) -> bool {
    matches!(
        code,
        "http"
            | "network"
            | "http_request"
            | "http_timeout"
            | "http_transport"
            | "transport"
            | "timeout"
            | "fetch_failed"
    )
}

fn retry_delay(res: &Result<HttpResponse, HostError>, attempt: u64) -> u64 {
    if let Ok(r) = res
        && r.status == 429
        && let Some((_, raw)) = r
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("retry-after"))
        && let Ok(seconds) = raw.trim().parse::<u64>()
    {
        return seconds.min(5) * 1000;
    }
    let jitter = crate::random_bytes_32().map_or(0, |bytes| u64::from(bytes[0]) % 100);
    (200 << attempt) + jitter
}

pub async fn request_with_retry<H: Host>(
    host: &H,
    req: &HttpRequest,
    mode: RetryMode,
) -> Result<HttpResponse, HostError> {
    send_with_retry(req, mode, || {
        call_json(host, services::HTTP, "request", req)
    })
    .await
}

pub async fn send_with_retry<F, Fut>(
    req: &HttpRequest,
    mode: RetryMode,
    mut send: F,
) -> Result<HttpResponse, HostError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<HttpResponse, HostError>>,
{
    let path = req
        .url
        .split('?')
        .next()
        .unwrap_or_default()
        .trim_end_matches('/');
    if mode == RetryMode::None
        || (req.method.eq_ignore_ascii_case("POST") && path.ends_with("/commands"))
    {
        return send().await;
    }
    let budget = req
        .timeout_ms
        .unwrap_or(DEFAULT_BOAT_TIMEOUT_MS)
        .min(DEFAULT_BOAT_TIMEOUT_MS);
    crate::lease::bounded(
        budget,
        retry_transient(
            req,
            send,
            crate::lease::now_epoch_ms().saturating_add(budget),
        ),
    )
    .await
    .ok_or_else(|| HostError::new("http_timeout", "Boat retry deadline exceeded"))?
}

async fn retry_transient<F, Fut>(
    req: &HttpRequest,
    mut send: F,
    deadline: u64,
) -> Result<HttpResponse, HostError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<HttpResponse, HostError>>,
{
    let mut result = send().await;
    for attempt in 0..2 {
        if !transient(&result) {
            break;
        }
        let delay = retry_delay(&result, attempt);
        if crate::lease::now_epoch_ms().saturating_add(delay) >= deadline {
            break;
        }
        crate::lease::sleep_ms(delay).await;
        if crate::lease::now_epoch_ms() >= deadline {
            break;
        }
        result = send().await;
        if req.method == "DELETE"
            && let Ok(r) = &mut result
            && r.status == 404
        {
            r.status = 200;
            r.body =
                json!({"ok":true,"operation":{"targetId":req.url.split('?').next().unwrap_or_default().trim_end_matches('/').rsplit('/').next()}}).to_string();
        }
    }
    result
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
        409 if body.to_ascii_lowercase().contains("vm is in use") => "boat_vm_in_use",
        409 if stopping(body) => "boat_sandbox_stopping",
        409 if starting(body) => "boat_sandbox_starting",
        409 if body.to_ascii_lowercase().contains("does not fit") => "boat_tier_rejected",
        400 | 422 => "boat_invalid_request",
        404 => "boat_not_found",
        401 => "boat_unauthorized",
        403 => "sandbox_unconfigured",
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

pub(crate) fn is_stopping_conflict(err: &HostError) -> bool {
    err.code == "boat_sandbox_stopping"
}

pub fn is_stopping_conflict_error(err: &HostError) -> bool {
    is_stopping_conflict(err)
}

pub fn is_starting_conflict_error(err: &HostError) -> bool {
    err.code == "boat_sandbox_starting"
}

pub fn is_not_found_error(err: &HostError) -> bool {
    err.code == "boat_not_found"
}

fn parse_optional_sandbox(id: &str, res: &Value) -> Result<Option<SandboxRecord>, HostError> {
    if !res.get("sandbox").is_some_and(Value::is_object) {
        return Ok(None);
    }
    if let Some(other) = res["sandbox"].get("id")
        && other != id
    {
        return Err(HostError::new(
            "boat_ownership",
            "Sandbox response for another sandbox",
        ));
    }
    let mut rec = parse_sandbox_record(res);
    if rec.id.is_empty() {
        rec.id = id.to_owned();
    }
    Ok((!rec.state.is_empty()).then_some(rec))
}

pub async fn resume_sandbox<H: Host>(
    host: &H,
    cfg: &Connection,
    id: &str,
    machine: &str,
    ttl: u64,
) -> Result<Option<SandboxRecord>, HostError> {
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
    parse_optional_sandbox(id, &res)
}

pub fn is_vm_in_use_error(error: &HostError) -> bool {
    error.code == "boat_vm_in_use"
        || (matches!(error.code.as_str(), "busy" | "lease") && error.message == "VM is in use")
}

pub async fn stop_sandbox<H: Host>(
    host: &H,
    cfg: &Connection,
    id: &str,
) -> Result<Option<SandboxRecord>, HostError> {
    let res = boat_json(
        host,
        cfg,
        "POST",
        &format!("/sandboxes/{id}/stop"),
        Some(json!({})),
    )
    .await?;
    parse_optional_sandbox(id, &res)
}


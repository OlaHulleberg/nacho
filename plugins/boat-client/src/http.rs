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
    let lower = snippet.to_ascii_lowercase();
    let code = match status {
        _ if status == 504 || parsed["code"] == "sandbox_unresponsive" => {
            "boat_sandbox_unresponsive"
        }
        409 if parsed["code"] == "sandbox_stopping"
            || lower.contains("stopping")
            || lower.contains("archiv") =>
        {
            "boat_sandbox_stopping"
        }
        404 => "boat_not_found",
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

pub(crate) fn is_stopping_conflict(err: &HostError) -> bool {
    err.code == "boat_sandbox_stopping"
}

pub fn is_stopping_conflict_error(err: &HostError) -> bool {
    is_stopping_conflict(err)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::{HostFuture, block_on};
    use std::sync::Mutex;

    struct StaticHttp(Mutex<Value>);

    impl Host for StaticHttp {
        fn call<'a>(
            &'a self,
            _: &'a str,
            _: &'a str,
            _: Value,
        ) -> HostFuture<'a, Result<Value, HostError>> {
            let body = self.0.lock().unwrap_or_else(|e| e.into_inner()).to_string();
            let resp = HttpResponse {
                status: 200,
                headers: BTreeMap::new(),
                body,
            };
            let encoded = serde_json::to_value(resp).unwrap_or(Value::Null);
            Box::pin(async move { Ok(encoded) })
        }

        fn emit<'a>(&'a self, _: &'a str, _: Value) -> HostFuture<'a, Result<(), HostError>> {
            Box::pin(async { Ok(()) })
        }
    }

    #[test]
    fn resume_sandbox_parses_ready_record_and_handles_legacy_empty_response() -> Result<(), HostError>
    {
        let cfg = Connection {
            api_key: "boat_test".into(),
            ..Default::default()
        };
        let ready_host = StaticHttp(Mutex::new(json!({
            "ok": true,
            "sandbox": {
                "id": "sbx_1",
                "state": "ready",
                "type": "default",
                "archiveAfter": "2099-01-01T00:00:00Z"
            }
        })));
        let parsed = block_on(resume_sandbox(&ready_host, &cfg, "sbx_1", "default", 300))?;
        let Some(rec) = parsed else {
            return Err(HostError::new("test", "expected parsed SandboxRecord"));
        };
        assert_eq!(rec.id, "sbx_1");
        assert_eq!(rec.state, "ready");
        assert_eq!(rec.machine_type.as_deref(), Some("default"));
        assert!(rec.archive_after_ms.is_some());

        let legacy_host = StaticHttp(Mutex::new(json!({ "ok": true })));
        let legacy = block_on(resume_sandbox(&legacy_host, &cfg, "sbx_1", "default", 300))?;
        assert!(legacy.is_none());

        let wrong_id = StaticHttp(Mutex::new(json!({
            "ok": true,
            "sandbox": { "id": "sbx_other", "state": "ready" }
        })));
        let err = block_on(resume_sandbox(&wrong_id, &cfg, "sbx_1", "default", 300))
            .err()
            .ok_or_else(|| HostError::new("test", "expected ownership error"))?;
        assert_eq!(err.code, "boat_ownership");

        let archiving_host = StaticHttp(Mutex::new(json!({
            "ok": true,
            "sandbox": { "id": "sbx_1", "state": "archiving" }
        })));
        let stopped = block_on(stop_sandbox(&archiving_host, &cfg, "sbx_1"))?;
        assert_eq!(
            stopped.as_ref().map(|r| r.state.as_str()),
            Some("archiving")
        );
        let conflict = map_http_error(
            409,
            &json!({"code": "sandbox_stopping", "message": "Sandbox is still stopping"}).to_string(),
        );
        assert!(is_stopping_conflict_error(&conflict));
        assert!(is_not_found_error(&map_http_error(404, "not found")));
        Ok(())
    }
}

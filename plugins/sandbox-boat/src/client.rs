use std::collections::BTreeMap;

use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::services;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_json};
use crate::manifest::{DEFAULT_API_BASE, DEFAULT_MACHINE_TYPE, DEFAULT_TTL_SECONDS};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct BoatConfig {
    pub api_key: String,
    #[serde(default = "default_api_base")]
    pub api_base: String,
    #[serde(default = "default_machine_type")]
    pub machine_type: String,
    #[serde(default = "default_ttl")]
    pub ttl_seconds: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub available_machine_types: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_active_ttl_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_renew_interval_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ready_poll_interval_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ready_timeout_ms: Option<u64>,
}

fn default_api_base() -> String {
    DEFAULT_API_BASE.to_owned()
}

fn default_machine_type() -> String {
    DEFAULT_MACHINE_TYPE.to_owned()
}

fn default_ttl() -> u64 {
    DEFAULT_TTL_SECONDS
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BoatLimitsRes {
    #[serde(default)]
    pub can_start: bool,
    #[serde(default)]
    pub active_sandboxes: u32,
    #[serde(default)]
    pub max_active_sandboxes: u32,
    #[serde(default)]
    pub sandbox_plan_dollars: Option<f64>,
    #[serde(default)]
    pub plan_dollars: Option<f64>,
    #[serde(default)]
    pub plan_name: Option<String>,
    #[serde(default)]
    pub plan: Option<Value>,
    #[serde(default)]
    pub plan_included: Option<BoatPlanIncluded>,
    #[serde(default)]
    pub starts: Option<BoatStarts>,
    #[serde(default)]
    pub machine_types: Vec<BoatMachineAvailability>,
}

impl BoatLimitsRes {
    pub(crate) fn effective_plan_dollars(&self) -> Option<f64> {
        let nested = self.plan.as_ref().and_then(|p| {
            p.get("monthlyDollars")
                .or_else(|| p.get("sandboxPlanDollars"))
                .or_else(|| p.get("dollars"))
                .and_then(Value::as_f64)
        });
        [self.sandbox_plan_dollars, self.plan_dollars, nested]
            .into_iter()
            .flatten()
            .find(|&d| d > 0.0)
    }

    pub(crate) fn effective_plan_name(&self) -> Option<&str> {
        self.plan_name
            .as_deref()
            .or_else(|| self.plan.as_ref().and_then(Value::as_str))
            .or_else(|| {
                self.plan
                    .as_ref()
                    .and_then(|p| p.get("name").or_else(|| p.get("label")))
                    .and_then(Value::as_str)
            })
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BoatMachineAvailability {
    #[serde(default, rename = "type")]
    pub machine_type: String,
    #[serde(default)]
    pub available: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BoatPlanIncluded {
    #[serde(default)]
    pub vm_hours: f64,
    #[serde(default)]
    pub vm_hours_remaining: f64,
    #[serde(default)]
    pub period_end: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BoatStarts {
    #[serde(default)]
    pub day: Option<BoatStartWindow>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BoatStartWindow {
    #[serde(default)]
    pub limit: u64,
    #[serde(default)]
    pub remaining: u64,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BoatSandboxRecord {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub state: String,
    #[serde(default, rename = "type")]
    pub machine_type: Option<String>,
    #[serde(default)]
    pub archive_after: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BoatSandboxEnvelope {
    #[serde(default)]
    pub sandbox: BoatSandboxRecord,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BoatCommandRes {
    #[serde(default)]
    pub exit_code: Option<i32>,
    #[serde(default)]
    pub stdout: String,
    #[serde(default)]
    pub stderr: String,
    #[serde(default)]
    pub timed_out: bool,
    #[serde(default)]
    pub started_at: Option<String>,
    #[serde(default)]
    pub finished_at: Option<String>,
}

const DEFAULT_BOAT_TIMEOUT_MS: u64 = 30_000;

struct BoatCall<'a> {
    method: &'a str,
    path: &'a str,
    body: Option<Value>,
    idem_key: Option<&'a str>,
    timeout_ms: Option<u64>,
}

pub(crate) struct CreateSandboxSpec<'a> {
    pub session_id: &'a str,
    pub machine_type: &'a str,
    pub ttl_seconds: u64,
    pub idem_key: &'a str,
}

pub(crate) async fn get_limits<H: Host>(
    host: &H,
    cfg: &BoatConfig,
) -> Result<BoatLimitsRes, HostError> {
    request_json(
        host,
        cfg,
        BoatCall {
            method: "GET",
            path: "/limits",
            body: None,
            idem_key: None,
            timeout_ms: Some(DEFAULT_BOAT_TIMEOUT_MS),
        },
    )
    .await
}

pub(crate) async fn create_sandbox<H: Host>(
    host: &H,
    cfg: &BoatConfig,
    spec: &CreateSandboxSpec<'_>,
) -> Result<BoatSandboxRecord, HostError> {
    let body = json!({
        "type": spec.machine_type,
        "ttlSeconds": spec.ttl_seconds.max(1),
        "labels": {
            "nacho_managed": "true",
            "nacho_session": sanitize_label(spec.session_id),
        }
    });
    let env: BoatSandboxEnvelope = request_json(
        host,
        cfg,
        BoatCall {
            method: "POST",
            path: "/sandboxes",
            body: Some(body),
            idem_key: Some(spec.idem_key),
            timeout_ms: Some(DEFAULT_BOAT_TIMEOUT_MS),
        },
    )
    .await?;
    Ok(env.sandbox)
}

pub(crate) async fn get_sandbox<H: Host>(
    host: &H,
    cfg: &BoatConfig,
    sandbox_id: &str,
) -> Result<Option<BoatSandboxRecord>, HostError> {
    let path = format!("/sandboxes/{sandbox_id}");
    let resp = send_raw(
        host,
        cfg,
        BoatCall {
            method: "GET",
            path: &path,
            body: None,
            idem_key: None,
            timeout_ms: Some(DEFAULT_BOAT_TIMEOUT_MS),
        },
    )
    .await?;
    if resp.status == 404 {
        return Ok(None);
    }
    if resp.status >= 400 {
        return Err(map_http_error(resp.status, &resp.body));
    }
    let parsed: BoatSandboxEnvelope = serde_json::from_str(&resp.body)
        .map_err(|err| HostError::new("boat_decode", err.to_string()))?;
    Ok(Some(parsed.sandbox))
}

pub(crate) async fn resume_sandbox<H: Host>(
    host: &H,
    cfg: &BoatConfig,
    sandbox_id: &str,
    machine_type: &str,
    ttl_seconds: u64,
) -> Result<Option<BoatSandboxRecord>, HostError> {
    let path = format!("/sandboxes/{sandbox_id}/resume");
    let body = json!({
        "type": machine_type,
        "ttlSeconds": ttl_seconds.max(1),
    });
    let val: Value = request_json(
        host,
        cfg,
        BoatCall {
            method: "POST",
            path: &path,
            body: Some(body),
            idem_key: None,
            timeout_ms: Some(DEFAULT_BOAT_TIMEOUT_MS),
        },
    )
    .await?;
    let record = val
        .get("sandbox")
        .cloned()
        .and_then(|s| serde_json::from_value::<BoatSandboxRecord>(s).ok())
        .filter(|r| !r.state.is_empty() || !r.id.is_empty());
    Ok(record)
}

pub(crate) async fn patch_sandbox_ttl<H: Host>(
    host: &H,
    cfg: &BoatConfig,
    sandbox_id: &str,
    ttl_seconds: u64,
) -> Result<Value, HostError> {
    let path = format!("/sandboxes/{sandbox_id}");
    let body = json!({
        "ttlSeconds": ttl_seconds.max(1),
        "extendOnly": true,
    });
    request_json(
        host,
        cfg,
        BoatCall {
            method: "PATCH",
            path: &path,
            body: Some(body),
            idem_key: None,
            timeout_ms: Some(DEFAULT_BOAT_TIMEOUT_MS),
        },
    )
    .await
}

pub(crate) async fn stop_sandbox<H: Host>(
    host: &H,
    cfg: &BoatConfig,
    sandbox_id: &str,
) -> Result<(), HostError> {
    let path = format!("/sandboxes/{sandbox_id}/stop");
    let _: Value = request_json(
        host,
        cfg,
        BoatCall {
            method: "POST",
            path: &path,
            body: Some(json!({})),
            idem_key: None,
            timeout_ms: Some(DEFAULT_BOAT_TIMEOUT_MS),
        },
    )
    .await?;
    Ok(())
}

pub(crate) async fn write_file<H: Host>(
    host: &H,
    cfg: &BoatConfig,
    sandbox_id: &str,
    path: &str,
    content: &str,
) -> Result<(), HostError> {
    let endpoint = format!("/sandboxes/{sandbox_id}/files");
    let body = json!({
        "path": path,
        "content": content,
        "encoding": "utf8",
    });
    let _: Value = request_json(
        host,
        cfg,
        BoatCall {
            method: "PUT",
            path: &endpoint,
            body: Some(body),
            idem_key: None,
            timeout_ms: Some(60_000),
        },
    )
    .await?;
    Ok(())
}

pub(crate) async fn delete_file<H: Host>(
    host: &H,
    cfg: &BoatConfig,
    sandbox_id: &str,
    path: &str,
) -> Result<(), HostError> {
    let encoded = percent_encode(path);
    let endpoint = format!("/sandboxes/{sandbox_id}/files?path={encoded}");
    let resp = send_raw(
        host,
        cfg,
        BoatCall {
            method: "DELETE",
            path: &endpoint,
            body: None,
            idem_key: None,
            timeout_ms: Some(DEFAULT_BOAT_TIMEOUT_MS),
        },
    )
    .await?;
    if resp.status == 404 || resp.status < 400 {
        return Ok(());
    }
    Err(map_http_error(resp.status, &resp.body))
}

pub(crate) async fn run_command<H: Host>(
    host: &H,
    cfg: &BoatConfig,
    sandbox_id: &str,
    body: Value,
) -> Result<BoatCommandRes, HostError> {
    let path = format!("/sandboxes/{sandbox_id}/commands");
    let cmd_timeout_secs = body
        .get("timeoutSeconds")
        .and_then(Value::as_u64)
        .unwrap_or(60);
    let timeout_ms = cmd_timeout_secs.saturating_add(30).saturating_mul(1_000);
    request_json(
        host,
        cfg,
        BoatCall {
            method: "POST",
            path: &path,
            body: Some(body),
            idem_key: None,
            timeout_ms: Some(timeout_ms),
        },
    )
    .await
}

async fn request_json<H, T>(
    host: &H,
    cfg: &BoatConfig,
    call: BoatCall<'_>,
) -> Result<T, HostError>
where
    H: Host,
    T: DeserializeOwned,
{
    let resp = send_raw(host, cfg, call).await?;
    if resp.status >= 400 {
        return Err(map_http_error(resp.status, &resp.body));
    }
    serde_json::from_str(&resp.body)
        .map_err(|err| HostError::new("boat_decode", err.to_string()))
}

async fn send_raw<H: Host>(
    host: &H,
    cfg: &BoatConfig,
    call: BoatCall<'_>,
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

pub(crate) fn map_http_error(status: u16, body: &str) -> HostError {
    let snippet: String = body.trim().chars().take(240).collect();
    let code = match status {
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

pub(crate) fn is_active_state(state: &str) -> bool {
    matches!(state, "ready" | "idle" | "running" | "provisioned")
}

pub(crate) fn is_waking_state(state: &str) -> bool {
    matches!(
        state,
        "provisioning" | "cloning" | "resuming" | "starting" | "creating" | "pending" | "booting"
    )
}

fn sanitize_label(raw: &str) -> String {
    let clean: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/') {
                c
            } else {
                '_'
            }
        })
        .take(128)
        .collect();
    if clean.is_empty() {
        "session".to_owned()
    } else {
        clean
    }
}

fn percent_encode(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~' | b'/') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

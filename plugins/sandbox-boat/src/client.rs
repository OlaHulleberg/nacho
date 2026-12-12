use nacho_boat_client::http::{
    BoatCall, DEFAULT_BOAT_TIMEOUT_MS, map_http_error, percent_encode, request_json, send_raw,
};
pub(crate) use nacho_boat_client::{
    http::{resume_sandbox, stop_sandbox},
    lease::{SandboxRecord as BoatSandboxRecord, is_active_state, is_waking_state},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::host::{Host, HostError};
use crate::manifest::{DEFAULT_MACHINE_TYPE, DEFAULT_TTL_SECONDS};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct BoatConfig {
    #[serde(flatten)]
    pub connection: nacho_boat_client::Connection,
    #[serde(default = "default_machine_type")]
    pub machine_type: String,
    #[serde(default = "default_ttl")]
    pub ttl_seconds: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub available_machine_types: Vec<String>,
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

impl std::ops::Deref for BoatConfig {
    type Target = nacho_boat_client::Connection;
    fn deref(&self) -> &Self::Target {
        &self.connection
    }
}

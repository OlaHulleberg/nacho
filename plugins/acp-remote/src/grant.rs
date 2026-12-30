use nacho_contracts::acp_remote::{
    AcpDiscoveredCatalog, AcpHarnessProfile, AcpHostEndpoint, AcpRemoteConfig,
};
use nacho_contracts::services;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::api::{find_harness, load_config, resolve_zoned_endpoint};
use crate::host::{Host, HostError, decode};
use crate::{models, updates};

#[derive(Deserialize)]
pub(crate) struct Grant {
    pub deployment_id: Option<String>,
    pub endpoint: AcpHostEndpoint,
    pub expires_at_ms: Option<u64>,
    pub ticket: Option<Value>,
    pub harness: Option<AcpHarnessProfile>,
    pub catalog: Option<AcpDiscoveredCatalog>,
    idle_timeout_secs: u64,
    mcp_public_base_url: Option<String>,
    #[serde(default, alias = "mcp_root_session_id")]
    root_session_id: Option<String>,
}

impl Grant {
    pub fn config(&self) -> AcpRemoteConfig {
        AcpRemoteConfig {
            active_host_id: self.endpoint.host_id.clone(),
            idle_timeout_secs: self.idle_timeout_secs,
            mcp_public_base_url: self.mcp_public_base_url.clone(),
            ..Default::default()
        }
    }

    pub fn mcp_root_session_id(&self) -> Option<&str> {
        self.root_session_id
            .as_deref()
            .map(str::trim)
            .filter(|root| !root.is_empty())
    }
}

pub(crate) async fn prepare<H: Host>(host: &H, input: Value) -> Result<Value, HostError> {
    let cfg = load_config(host).await?;
    let sid = input["session_id"].as_str();
    let mut result = json!({"idle_timeout_secs":cfg.idle_timeout_secs,"mcp_public_base_url":cfg.mcp_public_base_url});
    if let Some(id) = input["harness_id"].as_str() {
        let harness = find_harness(host, &cfg, id).await?;
        if !harness.enabled {
            return Err(HostError::new(
                "acp_harness",
                "The selected harness is disabled",
            ));
        }
        if input["ephemeral"] == true && harness.launch.agent_only.is_some() {
            return Err(agent_only());
        }
        if input["ephemeral"] == true && harness.auth.is_some()
            && !crate::auth::load_cached_status(host, &cfg.active_host_id, id)
                .await
                .is_some_and(|s| s.state == nacho_contracts::acp_remote::AcpAuthState::SignedIn)
        {
            return Err(unavailable());
        }
        result["catalog"] = json!(models::load_cached_catalog(host, &cfg.active_host_id, id).await);
        result["harness"] = json!(harness);
    }
    let zone = grant_zone(host, &input).await?;
    if zone != "root" && input["ephemeral"] == true {
        return Err(unavailable());
    }
    let force_refresh = input["force_refresh"] == true;
    result["endpoint"] = if input["ephemeral"] == true {
        json!(updates::resolve_warm_endpoint_no_wake(host, &cfg)
            .await
            .ok_or_else(unavailable)?)
    } else {
        json!(resolve_zoned_endpoint(host, &cfg, sid, force_refresh, &zone).await?)
    };
    Ok(result)
}

pub(crate) async fn acquire<H: Host>(
    host: &H,
    sid: &str,
    id: Option<&str>,
) -> Result<Grant, HostError> {
    acquire_opt(host, sid, id, false).await
}

pub(crate) async fn acquire_refreshed<H: Host>(
    host: &H,
    sid: &str,
    id: Option<&str>,
) -> Result<Grant, HostError> {
    acquire_opt(host, sid, id, true).await
}

async fn acquire_opt<H: Host>(
    host: &H,
    sid: &str,
    id: Option<&str>,
    force_refresh: bool,
) -> Result<Grant, HostError> {
    let input = if force_refresh {
        json!({"session_id": sid, "harness_id": id, "force_refresh": true})
    } else {
        json!({"session_id": sid, "harness_id": id})
    };
    acquire_input(host, id, input).await
}

pub(crate) fn agent_only() -> HostError {
    HostError::new("acp_agent_only", "Agent sessions do not support text completion")
}

pub(crate) fn unavailable() -> HostError {
    HostError::new("acp_unavailable", "No active endpoint for text completion")
}

pub(crate) async fn acquire_warm<H: Host>(host: &H, id: &str) -> Result<Grant, HostError> {
    acquire_input(host, Some(id), json!({"ephemeral":true,"harness_id":id})).await
}

async fn acquire_input<H: Host>(
    host: &H,
    id: Option<&str>,
    input: Value,
) -> Result<Grant, HostError> {
    let Some(runtime) = crate::cloud::runtime(host).await? else {
        return decode(prepare(host, input).await?);
    };
    if input["ephemeral"] == true
        && !crate::cloud::cached(host, &runtime).await?.is_some_and(|p| p.fast_text_ready)
    {
        return Err(unavailable());
    }
    if let Some(id) = id {
        let harness = find_harness(host, &AcpRemoteConfig::default(), id).await?;
        if input["ephemeral"] == true && harness.launch.agent_only.is_some() {
            return Err(agent_only());
        }
    }
    let result = host
        .call(services::RUNTIMES, "acp_grant", input)
        .await
        .map_err(|mut error| {
            error.message = format!("[{}] {}", error.code, error.message);
            error
        })?;
    let ticket = result.get("ticket").cloned();
    let valid = result["expires_at_ms"]
        .as_u64()
        .is_some_and(|at| at > updates::now_epoch_ms())
        && result["revision"].is_u64()
        && result["harness"]["id"].as_str() == id;
    if valid && let Ok(grant) = decode(result) {
        return Ok(grant);
    }
    release(host, ticket).await;
    Err(HostError::new("acp_grant", "Invalid or expired pool grant"))
}

pub(crate) async fn release<H: Host>(host: &H, ticket: Option<Value>) {
    if let Some(ticket) = ticket {
        let _ = host.call(services::RUNTIMES, "acp_release", ticket).await;
    }
}

pub(crate) fn redact(endpoint: &AcpHostEndpoint, mut error: HostError) -> HostError {
    for value in std::iter::once(&endpoint.endpoint_url).chain(endpoint.headers.values()) {
        let secret = value
            .strip_prefix("Bearer ")
            .unwrap_or(value)
            .trim_end_matches('/');
        if !secret.is_empty() {
            error.message = error.message.replace(secret, "[redacted]");
        }
    }
    error
}

pub(crate) async fn grant_zone(host: &impl Host, input: &Value) -> Result<String, HostError> {
    if let Some(zone) = input["zone_id"].as_str() {
        return Ok(zone.into());
    }
    let Some(id) = input["session_id"].as_str().filter(|id| !id.is_empty()) else {
        return Ok("root".into());
    };
    let res: nacho_contracts::session::GetSessionRes = decode(
        host.call(services::SESSION, "get_session", json!({"id":id}))
            .await?,
    )?;
    res.session.map(|s| s.zone_id).ok_or_else(unavailable)
}

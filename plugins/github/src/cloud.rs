use std::collections::BTreeMap;

use nacho_contracts::github::{
    GithubAuthorityApiReq, GithubAuthorityApiRes, GithubAuthoritySetPolicyReq, GithubConfig,
    GithubCloudAccountView, GithubCloudWritePolicy,
};
use nacho_contracts::http::HttpResponse;
use nacho_contracts::services;
use serde_json::{Value, json};

use crate::host::{Host, HostError};
use crate::manifest::DEFAULT_API_BASE;

fn unavailable(error: HostError) -> HostError {
    if matches!(
        error.code.as_str(),
        "service_not_found" | "unknown_service" | "deserialize" | "kernel" | "unknown_method"
    ) || error.code == "github_authority_unavailable"
    {
        HostError::new(
            "github_authority_unavailable",
            "Cloud GitHub authority is unavailable. Cloud GitHub features are disabled.",
        )
    } else {
        error
    }
}

pub(crate) async fn account<H: Host>(host: &H) -> Result<GithubCloudAccountView, HostError> {
    let value = host
        .call(services::GITHUB_AUTHORITY, "account_status", Value::Null)
        .await
        .map_err(unavailable)?;
    serde_json::from_value(value).map_err(|_| {
        HostError::new(
            "github_authority_unavailable",
            "Cloud GitHub authority returned an invalid account response.",
        )
    })
}

pub(crate) fn config_from_view(view: &GithubCloudAccountView) -> Result<GithubConfig, HostError> {
    if !view.connected {
        return Err(HostError::new(
            "github_unconfigured",
            "GitHub is not connected in Cloud settings.",
        ));
    }
    Ok(GithubConfig {
        token: String::new(),
        auth_mode: view.auth_mode.unwrap_or_default(),
        account: view.account.clone(),
        app_id: view.app_id.clone(),
        installation_id: view.installation_id.clone(),
        api_base: Some(DEFAULT_API_BASE.to_owned()),
        credential_generation: Some(view.credential_generation),
        policy_revision: Some(view.policy_revision),
    })
}

pub(crate) async fn config<H: Host>(host: &H) -> Result<GithubConfig, HostError> {
    let view = account(host).await?;
    config_from_view(&view)
}

pub(crate) async fn api_request<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    method: &str,
    relative_path: &str,
    body: Option<&Value>,
) -> Result<HttpResponse, HostError> {
    let req = GithubAuthorityApiReq {
        method: method.to_owned(),
        relative_path: relative_path.to_owned(),
        body: body.cloned(),
        expected_generation: cfg.credential_generation,
        expected_policy_revision: cfg.policy_revision,
    };
    let input = serde_json::to_value(&req)
        .map_err(|error| HostError::new("serialize", error.to_string()))?;
    let value = host
        .call(services::GITHUB_AUTHORITY, "api_request", input)
        .await
        .map_err(unavailable)?;
    let response: GithubAuthorityApiRes =
        serde_json::from_value(value).map_err(|_| {
            HostError::new(
                "github_authority_unavailable",
                "Cloud GitHub authority returned an invalid API response.",
            )
        })?;
    Ok(HttpResponse {
        status: response.status,
        headers: response
            .headers
            .into_iter()
            .collect::<BTreeMap<String, String>>(),
        body: response.body.unwrap_or_default(),
    })
}

pub(crate) async fn set_policy<H: Host>(
    host: &H,
    policy: GithubCloudWritePolicy,
    expected_policy_revision: u64,
    expected_generation: Option<u64>,
) -> Result<GithubCloudAccountView, HostError> {
    let req = GithubAuthoritySetPolicyReq {
        policy,
        expected_policy_revision,
        expected_generation,
        repo_policies: None,
    };
    let input = serde_json::to_value(&req)
        .map_err(|error| HostError::new("serialize", error.to_string()))?;
    let value = host
        .call(services::GITHUB_AUTHORITY, "set_policy", input)
        .await
        .map_err(unavailable)?;
    serde_json::from_value(value).map_err(|_| {
        HostError::new(
            "github_authority_unavailable",
            "Cloud GitHub authority returned an invalid policy response.",
        )
    })
}

pub(crate) async fn update_policy<H: Host>(
    host: &H,
    policy: GithubCloudWritePolicy,
    payload: &Value,
) -> Result<GithubCloudAccountView, HostError> {
    let view = account(host).await?;
    let expected_revision = payload
        .get("expected_policy_revision")
        .and_then(Value::as_u64)
        .unwrap_or(view.policy_revision);
    let expected_generation = payload
        .get("expected_generation")
        .and_then(Value::as_u64)
        .or(Some(view.credential_generation));
    set_policy(host, policy, expected_revision, expected_generation).await
}

pub(crate) fn cloud_marker(cfg: &GithubConfig) -> Option<String> {
    let generation = cfg.credential_generation?;
    let revision = cfg.policy_revision?;
    Some(format!("cloud:{generation}:{revision}"))
}

pub(crate) fn status_from_view(view: &GithubCloudAccountView) -> nacho_contracts::github::GithubStatusRes {
    nacho_contracts::github::GithubStatusRes {
        connected: view.connected,
        account: view.account.clone(),
        auth_mode: view.auth_mode,
        app_id: view.app_id.clone(),
        installation_id: view.installation_id.clone(),
        api_base: DEFAULT_API_BASE.to_owned(),
    }
}

pub(crate) fn write_policy(view: &GithubCloudAccountView) -> crate::write::WritePolicy {
    match view.policy {
        GithubCloudWritePolicy::FullAccess => crate::write::WritePolicy::FullAccess,
        GithubCloudWritePolicy::Ask | GithubCloudWritePolicy::ReadOnly => crate::write::WritePolicy::Ask,
    }
}

pub(crate) async fn emit_invalidation<H: Host>(host: &H) {
    let payload = json!({ "kind": "github_cloud_account" });
    let _ = host.emit(nacho_contracts::topics::GITHUB_UPDATED, payload.clone()).await;
    let _ = host.emit(nacho_contracts::topics::UI_UPDATED, payload).await;
}

#[allow(dead_code)]
pub(crate) fn cloud_settings_error() -> HostError {
    HostError::new(
        "cloud_settings_required",
        "Manage your GitHub account in Cloud settings (Settings -> GitHub -> Cloud account).",
    )
}

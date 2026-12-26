use nacho_contracts::github::{
    GithubAuthorityApiReq, GithubAuthorityApiRes, GithubAuthoritySetCoauthorReq,
    GithubAuthoritySetGitIdentityReq, GithubAuthoritySetPolicyReq, GithubCloudAccountView,
    GithubCloudWritePolicy, GithubConfig, GithubRuntimeAuthRes,
};
use nacho_contracts::http::HttpResponse;
use nacho_contracts::services;
use serde_json::{Value, json};

use crate::host::{Host, HostError, decode, encode};
use crate::manifest::DEFAULT_API_BASE;

fn unavailable(error: HostError) -> HostError {
    if matches!(
        error.code.as_str(),
        "service_not_found" | "unknown_service" | "deserialize" | "kernel" | "unknown_method"
    ) || error.code == "github_authority_unavailable"
    {
        HostError::new(
            "github_authority_unavailable",
            "GitHub settings are unavailable. Check your connection and try again.",
        )
    } else {
        error
    }
}

async fn cloud_runtime_target<H: Host>(host: &H) -> Result<Option<String>, HostError> {
    let Ok(value) = host
        .call(nacho_contracts::services::RUNTIMES, "list", Value::Null)
        .await
    else {
        return Ok(None);
    };
    let Ok(list) = decode::<nacho_contracts::runtime::ListRuntimesRes>(value) else {
        return Ok(None);
    };
    Ok(list
        .runtimes
        .into_iter()
        .find(|target| {
            target.enabled
                && target.readiness == nacho_contracts::runtime::RuntimeReadiness::Ready
                && target
                    .capabilities
                    .iter()
                    .any(|cap| cap == "integration_settings_v1")
        })
        .map(|target| target.service))
}

async fn cloud_settings<H: Host>(
    host: &H,
    action: &str,
    payload: Value,
) -> Result<Value, HostError> {
    let Some(service) = cloud_runtime_target(host).await? else {
        return Err(HostError::new(
            "cloud_settings_unavailable",
            "GitHub settings are unavailable. Check your connection and try again.",
        ));
    };
    let req = nacho_contracts::runtime::IntegrationSettingsReq {
        integration: "github".to_owned(),
        action: action.to_owned(),
        payload,
    };
    let input = encode(&req)?;
    let value = host.call(&service, "integration_settings", input).await?;
    let res: nacho_contracts::runtime::IntegrationSettingsRes = decode(value)?;
    if !res.ok {
        return Err(HostError::new(
            res.data
                .as_ref()
                .and_then(|data| data["error"].as_str())
                .unwrap_or("cloud_settings_failed"),
            res.message
                .unwrap_or_else(|| "GitHub settings request failed.".to_owned()),
        ));
    }
    Ok(res.data.unwrap_or(Value::Null))
}

pub(crate) async fn call<H: Host>(
    host: &H,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    if matches!(method, "sync_hook" | "pull_hook") {
        return if host.cloud() {
            host.call(services::GITHUB_AUTHORITY, method, input).await
        } else {
            cloud_settings(host, &method.replace('_', "-"), input).await
        };
    }
    if host.cloud() {
        host.call(services::GITHUB_AUTHORITY, method, input)
            .await
            .map_err(unavailable)
    } else {
        let action = if method == "account_status" {
            "status".to_owned()
        } else {
            method.replace('_', "-")
        };
        cloud_settings(host, &action, input)
            .await
            .map_err(unavailable)
    }
}

pub(crate) fn decode_view(value: Value) -> Result<GithubCloudAccountView, HostError> {
    if !value["connected"].is_boolean()
        || !value["credential_generation"].is_u64()
        || !value["policy_revision"].is_u64()
        || !value["policy"].is_string()
    {
        return Err(HostError::new(
            "github_authority_unavailable",
            "GitHub settings are unavailable. Check your connection and try again.",
        ));
    }
    decode(value).map_err(unavailable)
}

pub(crate) async fn account<H: Host>(host: &H) -> Result<GithubCloudAccountView, HostError> {
    decode_view(call(host, "account_status", json!({})).await?)
}

pub(crate) fn config_from_view(view: &GithubCloudAccountView) -> Result<GithubConfig, HostError> {
    if !view.connected {
        return Err(HostError::new(
            "github_unconfigured",
            "Connect GitHub in Settings → GitHub.",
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
        coauthor_commits: view.coauthor_commits,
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
        accept: None,
        method: method.to_owned(),
        relative_path: relative_path.to_owned(),
        body: body.cloned(),
        expected_generation: cfg.credential_generation,
        expected_policy_revision: cfg.policy_revision,
    };
    let input = encode(&req)?;
    let value = call(host, "api_request", input).await?;
    if !matches!(value["status"].as_u64(), Some(100..=599)) {
        return Err(HostError::new(
            "github_authority_unavailable",
            "Invalid GitHub API response.",
        ));
    }
    let response: GithubAuthorityApiRes = serde_json::from_value(value).map_err(|_| {
        HostError::new(
            "github_authority_unavailable",
            "Invalid GitHub API response.",
        )
    })?;
    Ok(HttpResponse {
        status: response.status,
        headers: response.headers,
        body: response.body.or(response.body_base64).unwrap_or_default(),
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
    let input = encode(&req)?;
    decode_view(call(host, "set_policy", input).await?)
}

pub(crate) async fn set_git_identity<H: Host>(
    host: &H,
    req: GithubAuthoritySetGitIdentityReq,
) -> Result<GithubCloudAccountView, HostError> {
    let input = encode(&req)?;
    decode_view(call(host, "set_git_identity", input).await?)
}

pub(crate) async fn set_coauthor<H: Host>(
    host: &H,
    req: GithubAuthoritySetCoauthorReq,
) -> Result<GithubCloudAccountView, HostError> {
    let input = encode(&req)?;
    decode_view(call(host, "set_coauthor", input).await?)
}

pub(crate) fn runtime_auth_from_view(view: &GithubCloudAccountView) -> GithubRuntimeAuthRes {
    GithubRuntimeAuthRes {
        connected: view.connected,
        git_name: view.git_identity.name.clone(),
        git_email: view.git_identity.email.clone(),
        credential_generation: view.credential_generation,
        policy_revision: view.policy_revision,
        git_identity_revision: view.git_identity_revision,
        coauthor_commits: view.coauthor_commits,
    }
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

pub(crate) fn status_from_view(
    view: &GithubCloudAccountView,
) -> nacho_contracts::github::GithubStatusRes {
    nacho_contracts::github::GithubStatusRes {
        connected: view.connected,
        account: view.account.clone(),
        auth_mode: view.auth_mode,
        app_id: view.app_id.clone(),
        installation_id: view.installation_id.clone(),
        api_base: DEFAULT_API_BASE.to_owned(),
    }
}

pub(crate) async fn emit_invalidation<H: Host>(host: &H) {
    let payload = json!({ "kind": "github_cloud_account" });
    let _ = host
        .emit(nacho_contracts::topics::GITHUB_UPDATED, payload.clone())
        .await;
    let _ = host
        .emit(nacho_contracts::topics::UI_UPDATED, payload)
        .await;
}

pub(crate) fn cloud_settings_error() -> HostError {
    HostError::new(
        "cloud_settings_required",
        "Manage your account in Settings → GitHub.",
    )
}

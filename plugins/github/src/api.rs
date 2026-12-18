mod repositories;

use nacho_contracts::decision::DecisionHandlerReq;
use nacho_contracts::github::{
    CloudGitFinishReq, CloudPushIntentReq, GithubConfigureReq,
};
use nacho_contracts::services;
use nacho_contracts::tools::{CancelTurnReq, InvokeToolReq};
use nacho_contracts::ui::{UiActionReq, UiActionRes};
use serde_json::{Value, json};

use crate::client;
use crate::host::{Host, HostError, decode, encode};
use crate::ops;
use crate::tools;
use crate::ui;
use crate::write::{self, WritePolicy};

pub(crate) async fn mount<H: Host>(host: &H) -> Result<(), HostError> {
    tools::register_tools(host).await;
    ui::register(host).await;
    if host.cloud() {
        write::migrate_cloud(host).await?;
    }
    let _ = client::sync_stored_account(host).await;
    write::recover_interrupted(host).await;
    Ok(())
}

pub(crate) async fn on_event<H: Host>(
    host: &H,
    topic: &str,
    data: Value,
) -> Result<(), HostError> {
    if topic == nacho_contracts::topics::AGENT_CANCEL_REQUESTED
        && let Ok(request) = decode::<CancelTurnReq>(data)
    {
        write::cancel_session(host, &request.session_id).await?;
    }
    Ok(())
}

pub(crate) async fn unmount<H: Host>(host: &H) -> Result<(), HostError> {
    tools::unregister_tools(host).await;
    ui::unregister(host).await;
    Ok(())
}

#[cfg(test)]
pub(crate) async fn dispatch<H: Host>(
    host: &H,
    service: &str,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    dispatch_with_caller(host, None, service, method, input).await
}

pub(crate) async fn dispatch_with_caller<H: Host>(
    host: &H,
    caller_plugin: Option<&str>,
    service: &str,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    if service != services::GITHUB {
        return Err(unknown(service, method));
    }
    if matches!(method, "cloud_push_intent" | "cloud_git_finish" | "cloud_git_account") {
        return dispatch_cloud_internal(host, caller_plugin, method, input).await;
    }
    if matches!(
        method,
        "create_repo"
            | "create_branch"
            | "put_file"
            | "commit_files"
            | "create_pr"
            | "merge_pr"
            | "create_issue"
            | "comment_issue"
    ) {
        return write::direct(host, method, input).await;
    }
    dispatch_basic(host, caller_plugin, service, method, input).await
}

async fn dispatch_basic<H: Host>(
    host: &H,
    caller_plugin: Option<&str>,
    service: &str,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    match method {
        "status" => encode(&client::sync_account(host).await?),
        "configure" => configure(host, decode(input)?).await,
        "sign_in" => sign_in(host).await,
        "sign_out" => sign_out(host).await,
        "get_credential" => get_credential(host, caller_plugin, decode(input)?).await,
        "whoami" => encode(&ops::whoami(host).await?),
        "invoke_tool" => encode(&tools::invoke_tool(host, decode::<InvokeToolReq>(input)?).await?),
        "render_ui" => ui::render(host, input).await,
        "write_state" => write::write_state(host).await,
        "resolve_decision" => resolve_decision(host, decode::<DecisionHandlerReq>(input)?).await,
        "ui_action" => encode(&ui_action(host, decode::<UiActionReq>(input)?).await?),
        _ => dispatch_read(host, service, method, input).await,
    }
}

async fn dispatch_read<H: Host>(
    host: &H,
    service: &str,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    match method {
        "get_file" => ops::get_file(host, decode(input)?).await,
        "list_prs" => ops::list_prs(host, decode(input)?).await,
        "read_pr" => ops::read_pr(host, decode(input)?).await,
        "list_issues" => ops::list_issues(host, decode(input)?).await,
        "read_issue" => ops::read_issue(host, decode(input)?).await,
        _ => Err(unknown(service, method)),
    }
}

async fn configure<H: Host>(host: &H, req: GithubConfigureReq) -> Result<Value, HostError> {
    let status = client::configure(host, req).await?;
    write::clear_credential_state(host).await?;
    encode(&status)
}

async fn sign_in<H: Host>(host: &H) -> Result<Value, HostError> {
    let status = client::sign_in_gh_cli(host).await?;
    write::clear_credential_state(host).await?;
    encode(&status)
}

async fn sign_out<H: Host>(host: &H) -> Result<Value, HostError> {
    let status = client::sign_out(host).await?;
    write::clear_credential_state(host).await?;
    encode(&status)
}

async fn get_credential<H: Host>(
    host: &H,
    caller_plugin: Option<&str>,
    req: nacho_contracts::accounts::AccountCredentialReq,
) -> Result<Value, HostError> {
    if host.cloud() {
        return Err(HostError::new(
            "forbidden_caller",
            "Cloud GitHub credentials are only available inside the Cloud authority and are never exposed to callers.",
        ));
    }
    if caller_plugin.is_none() {
        return Err(HostError::new(
            "forbidden_caller",
            "GitHub credentials are only available to trusted integration plugins.",
        ));
    }
    encode(&client::get_credential(host, req).await?)
}

async fn ui_action<H: Host>(host: &H, request: UiActionReq) -> Result<UiActionRes, HostError> {
    if host.cloud()
        && matches!(
            request.action_id.as_str(),
            "sign_in" | "sign_out" | "configure" | "configure_token" | "cloud_connect"
        )
    {
        return Ok(failed(
            "Manage your GitHub account in Cloud settings. Local sign-in and token configuration are disabled for Cloud sessions.",
        ));
    }
    match request.action_id.as_str() {
        "sign_in" => ui_result(sign_in(host).await),
        "sign_out" => ui_result(sign_out(host).await),
        "configure" => {
            let req = decode::<GithubConfigureReq>(request.payload)?;
            ui_result(configure(host, req).await)
        }
        "configure_token" => configure_token(host, &request.payload).await,
        "cloud_connect" => cloud_connect(host, &request.payload).await,
        "cloud_disconnect" => cloud_disconnect(host, &request.payload).await,
        "cloud_reset" => cloud_reset(host, &request.payload).await,
        "cloud_set_policy" => cloud_set_policy(host, &request.payload).await,
        _ => policy_action(host, request).await,
    }
}

async fn policy_action<H: Host>(host: &H, request: UiActionReq) -> Result<UiActionRes, HostError> {
    match request.action_id.as_str() {
        "set_repo_policy"
        | "delete_repo_policy"
        | "cloud_set_repo_policy"
        | "cloud_delete_repo_policy" => {
            repositories::action(host, &request.action_id, request.payload).await
        }
        "cloud_clear_thread_grants" => {
            let mut result = cloud_set_policy(host, &request.payload).await?;
            if result.ok {
                result.message = Some("Cloud thread approvals cleared".to_owned());
            }
            Ok(result)
        }
        "clear_thread_grants" if !host.cloud() => {
            write::policy::invalidate_local_grants(host).await?;
            write::emit_state_ui(host).await;
            Ok(UiActionRes {
                ok: true,
                message: Some("Local thread approvals cleared".to_owned()),
                data: Value::Null,
            })
        }
        "set_write_policy" => set_write_policy(host, &request.payload).await,
        "reset_write_grants" => {
            write::reset_grants(host).await?;
            let message = if host.cloud() {
                "Cloud GitHub now asks before writing by default"
            } else {
                "GitHub now asks before writing by default"
            };
            Ok(UiActionRes {
                ok: true,
                message: Some(message.to_owned()),
                data: Value::Null,
            })
        }
        other => Ok(UiActionRes {
            ok: false,
            message: Some(format!("unsupported github action {other}")),
            data: Value::Null,
        }),
    }
}

async fn set_write_policy<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let Some(policy) = payload
        .get("policy")
        .and_then(Value::as_str)
        .and_then(WritePolicy::parse)
    else {
        return Ok(failed("Invalid GitHub write policy"));
    };
    write::set_policy(host, policy).await?;
    let message = match policy {
        WritePolicy::FullAccess => "GitHub now allows writes by default",
        WritePolicy::Ask => "GitHub now asks before writing by default",
    };
    Ok(UiActionRes {
        ok: true,
        message: Some(message.to_owned()),
        data: encode(&policy)?,
    })
}

pub(crate) async fn cloud_settings_view<H: Host>(
    host: &H,
) -> Result<nacho_contracts::github::GithubCloudAccountView, HostError> {
    if host.cloud() {
        crate::cloud::account(host).await
    } else {
        decode(cloud_settings(host, "status", json!({})).await?)
    }
}

async fn cloud_runtime_target<H: Host>(host: &H) -> Result<Option<String>, HostError> {
    let Ok(value) = host.call(nacho_contracts::services::RUNTIMES, "list", Value::Null).await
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
            "No ready Cloud runtime advertises integration settings.",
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
            "cloud_settings_failed",
            res.message
                .unwrap_or_else(|| "Cloud GitHub settings request failed.".to_owned()),
        ));
    }
    Ok(res.data.unwrap_or(Value::Null))
}

async fn cloud_connect<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let token = payload
        .get("token")
        .or_else(|| payload.get("fields").and_then(|fields| fields.get("github-cloud-token")))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let Some(token) = token else {
        return Ok(failed("Enter a GitHub token for the Cloud account"));
    };
    let mut body = json!({ "token": token });
    if let Some(mode) = payload.get("auth_mode").and_then(Value::as_str) {
        body["auth_mode"] = json!(mode);
    }
    if let Some(app_id) = payload.get("app_id").and_then(Value::as_str) {
        body["app_id"] = json!(app_id);
    }
    if let Some(installation_id) = payload.get("installation_id").and_then(Value::as_str)
        && !installation_id.trim().is_empty()
    {
        body["installation_id"] = json!(installation_id);
    }
    if let Some(generation) = payload.get("expected_generation").and_then(Value::as_u64) {
        body["expected_generation"] = json!(generation);
    }
    if let Some(revision) = payload.get("expected_policy_revision").and_then(Value::as_u64) {
        body["expected_policy_revision"] = json!(revision);
    }
    ui_result(cloud_settings(host, "connect", body).await)
}

async fn cloud_disconnect<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    ui_result(cloud_settings(host, "disconnect", payload.clone()).await)
}

async fn cloud_reset<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    ui_result(cloud_settings(host, "reset", payload.clone()).await)
}

async fn cloud_set_policy<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let Some(policy) = payload
        .get("policy")
        .and_then(Value::as_str)
        .and_then(nacho_contracts::github::GithubCloudWritePolicy::parse)
    else {
        return Ok(failed("Invalid GitHub Cloud write policy"));
    };
    let Some(revision) = payload["expected_policy_revision"].as_u64() else {
        return Ok(failed(
            "Refresh GitHub settings before changing Cloud access.",
        ));
    };
    let Some(generation) = payload["expected_generation"].as_u64() else {
        return Ok(failed(
            "Refresh GitHub settings before changing Cloud access.",
        ));
    };
    let result = if host.cloud() {
        crate::cloud::set_policy(host, policy, revision, Some(generation))
            .await
            .and_then(|v| encode(&v))
    } else {
        let body = json!({
            "policy": policy,
            "expected_generation": generation,
            "expected_policy_revision": revision,
        });
        cloud_settings(host, "set-policy", body).await
    };
    crate::cloud::emit_invalidation(host).await;
    write::emit_state_ui(host).await;
    ui_result(result)
}

async fn resolve_decision<H: Host>(
    host: &H,
    request: DecisionHandlerReq,
) -> Result<Value, HostError> {
    let action = match write::decision::parse_action(request.action_id.as_deref()) {
        Ok(action) => action,
        Err(error) => {
            let _ = write::fail_request(host, &request.request_id, &error.message).await;
            return encode(&write::decision::failed_response(&error.message));
        }
    };
    match write::decide(host, &request.request_id, action).await {
        Ok(result) => encode(&write::decision::handler_response(action, result)),
        Err(error) => encode(&write::decision::failed_response(&error.message)),
    }
}

async fn configure_token<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let token = payload
        .get("fields")
        .and_then(|fields| fields.get("github-token"))
        .and_then(Value::as_str)
        .or_else(|| payload.get("token").and_then(Value::as_str))
        .map(str::trim)
        .filter(|token| !token.is_empty());
    let Some(token) = token else {
        return Ok(failed("Enter a GitHub token"));
    };
    let existing = crate::store::load_config(host).await.ok().flatten();
    let req = GithubConfigureReq {
        token: token.to_owned(),
        auth_mode: nacho_contracts::github::GithubAuthMode::Token,
        app_id: None,
        installation_id: None,
        api_base: existing.and_then(|cfg| cfg.api_base),
    };
    ui_result(configure(host, req).await)
}

fn ui_result(result: Result<Value, HostError>) -> Result<UiActionRes, HostError> {
    match result {
        Ok(data) => Ok(UiActionRes {
            ok: true,
            message: None,
            data,
        }),
        Err(error) => Ok(failed(&error.message)),
    }
}

fn failed(message: &str) -> UiActionRes {
    UiActionRes {
        ok: false,
        message: Some(message.to_owned()),
        data: Value::Null,
    }
}

fn unknown(service: &str, method: &str) -> HostError {
    HostError::new(
        "unknown_method",
        format!("unsupported call {service}.{method}"),
    )
}

fn ensure_workspace_git_caller(caller: Option<&str>) -> Result<(), HostError> {
    match caller {
        None | Some("nacho.cf.workspace-git") => Ok(()),
        Some(_) => Err(HostError::new(
            "forbidden_caller",
            "Cloud Git internal methods are only available to the workspace Git service.",
        )),
    }
}

async fn dispatch_cloud_internal<H: Host>(
    host: &H,
    caller_plugin: Option<&str>,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    ensure_workspace_git_caller(caller_plugin)?;
    if method == "cloud_push_intent" {
        return encode(&write::cloud_push_intent(host, decode::<CloudPushIntentReq>(input)?).await?);
    }
    if method == "cloud_git_account" {
        let view = crate::cloud::account(host).await?;
        return Ok(json!({
            "connected": view.connected,
            "credential_generation": view.credential_generation,
            "policy_revision": view.policy_revision,
        }));
    }
    encode(&write::cloud_git_finish(host, decode::<CloudGitFinishReq>(input)?).await?)
}

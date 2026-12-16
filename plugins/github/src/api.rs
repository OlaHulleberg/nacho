use nacho_contracts::github::GithubConfigureReq;
use nacho_contracts::services;
use nacho_contracts::tools::{CancelTurnReq, InvokeToolReq};
use nacho_contracts::ui::{UiActionReq, UiActionRes};
use serde_json::Value;

use crate::client;
use crate::host::{Host, HostError, decode, encode};
use crate::ops;
use crate::shell_guard;
use crate::tools;
use crate::ui;
use crate::write::{self, Decision, WritePolicy};

pub(crate) async fn mount<H: Host>(host: &H) -> Result<(), HostError> {
    tools::register_tools(host).await;
    ui::register(host).await;
    let _ = client::sync_stored_account(host).await;
    write::recover_interrupted(host).await;
    shell_guard::sync(host).await;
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
    shell_guard::clear(host).await;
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
        "ui_action" => encode(&ui_action(host, decode::<UiActionReq>(input)?).await?),
        "create_repo"
        | "create_branch"
        | "put_file"
        | "commit_files"
        | "create_pr"
        | "merge_pr"
        | "create_issue"
        | "comment_issue" => write::direct(host, method, input).await,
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
    shell_guard::sync(host).await;
    encode(&status)
}

async fn sign_in<H: Host>(host: &H) -> Result<Value, HostError> {
    let status = client::sign_in_gh_cli(host).await?;
    write::clear_credential_state(host).await?;
    shell_guard::sync(host).await;
    encode(&status)
}

async fn sign_out<H: Host>(host: &H) -> Result<Value, HostError> {
    let status = client::sign_out(host).await?;
    write::clear_credential_state(host).await?;
    shell_guard::sync(host).await;
    encode(&status)
}

async fn get_credential<H: Host>(
    host: &H,
    caller_plugin: Option<&str>,
    req: nacho_contracts::accounts::AccountCredentialReq,
) -> Result<Value, HostError> {
    if caller_plugin.is_none() {
        return Err(HostError::new(
            "forbidden_caller",
            "GitHub credentials are only available to trusted integration plugins.",
        ));
    }
    encode(&client::get_credential(host, req).await?)
}

async fn ui_action<H: Host>(host: &H, request: UiActionReq) -> Result<UiActionRes, HostError> {
    match request.action_id.as_str() {
        "sign_in" => ui_result(sign_in(host).await),
        "sign_out" => ui_result(sign_out(host).await),
        "configure" => {
            let req = decode::<GithubConfigureReq>(request.payload)?;
            ui_result(configure(host, req).await)
        }
        "configure_token" => configure_token(host, &request.payload).await,
        "approve_write" => decide(host, &request.payload, Decision::Accept).await,
        "always_accept_write" => decide(host, &request.payload, Decision::Always).await,
        "reject_write" => decide(host, &request.payload, Decision::Reject).await,
        "set_write_policy" => set_write_policy(host, &request.payload).await,
        "reset_write_grants" => {
            write::reset_grants(host).await?;
            Ok(UiActionRes {
                ok: true,
                message: Some("GitHub writes now ask for approval again".to_owned()),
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
        WritePolicy::FullAccess => "GitHub full access enabled: writes run without approval",
        WritePolicy::Ask => "GitHub writes now ask for approval",
    };
    Ok(UiActionRes {
        ok: true,
        message: Some(message.to_owned()),
        data: encode(&policy)?,
    })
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

async fn decide<H: Host>(
    host: &H,
    payload: &Value,
    decision: Decision,
) -> Result<UiActionRes, HostError> {
    let Some(request_id) = payload
        .get("request_id")
        .and_then(Value::as_str)
        .filter(|id| !id.trim().is_empty())
    else {
        return Ok(failed("Missing GitHub approval request"));
    };
    match write::decide(host, request_id, decision).await {
        Ok(result) => {
            let summary = result.summary.clone();
            Ok(UiActionRes {
                ok: result.ok || decision == Decision::Reject,
                message: Some(summary),
                data: encode(&result)?,
            })
        }
        Err(error) => Ok(failed(&error.message)),
    }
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

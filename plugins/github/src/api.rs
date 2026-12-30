mod repositories;

use nacho_contracts::decision::DecisionHandlerReq;
use nacho_contracts::github::{
    CloudGitFinishReq, CloudPushIntentReq, GithubAuthoritySetCoauthorReq,
    GithubAuthoritySetGitIdentityReq, GithubCloudWritePolicy as WritePolicy,
};
use nacho_contracts::services;
use nacho_contracts::tools::{CancelTurnReq, InvokeToolReq};
use nacho_contracts::ui::{UiActionReq, UiActionRes};
use serde_json::{Value, json};

use crate::client;
use crate::host::{Host, HostError, call_json, decode, encode};
use crate::ops;
use crate::tools;
use crate::ui;
use crate::write;

pub(crate) const SYNC_ACCOUNT: &str = "github.sync_account";

pub(crate) async fn mount<H: Host>(host: &H) -> Result<(), HostError> {
    for req in crate::policy_rules::registrations(crate::manifest::ID) {
        let _ = host
            .call(services::PERMISSIONS, "register", json!(req))
            .await;
    }
    ui::register(host).await;
    if host.cloud() {
        write::migrate_cloud(host).await?;
    }
    let _: Result<Value, _> = call_json(
        host,
        services::TIMER,
        "schedule",
        &nacho_contracts::timer::ScheduleTimerReq {
            timer_id: Some(SYNC_ACCOUNT.into()),
            topic: SYNC_ACCOUNT.into(),
            delay_ms: 100,
            owner_plugin_id: crate::manifest::ID.into(),
            payload: json!({}),
        },
    )
    .await;
    write::recover_interrupted(host).await;
    Ok(())
}

pub(crate) async fn on_event<H: Host>(host: &H, topic: &str, data: Value) -> Result<(), HostError> {
    if topic == SYNC_ACCOUNT {
        let _ = client::sync_account(host).await;
    }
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
    client::unregister_account(host).await;
    Ok(())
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
    if matches!(
        method,
        "whoami" | "get_file" | "list_prs" | "read_pr" | "list_issues" | "read_issue"
    ) {
        tools::check(
            host,
            input["session_id"].as_str().unwrap_or_default(),
            method,
            &input,
            false,
        )
        .await?;
    }
    if matches!(method, "submit_listener" | "sync_hook" | "pull_hook") {
        return listener(host, caller_plugin, method, input).await;
    }
    if matches!(
        method,
        "cloud_push_intent" | "cloud_git_finish" | "cloud_git_account"
    ) {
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
    dispatch_basic(host, service, method, input).await
}

async fn dispatch_basic<H: Host>(
    host: &H,
    service: &str,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    match method {
        "status" => encode(&client::sync_account(host).await?),
        "configure" | "sign_in" | "sign_out" => Err(crate::cloud::cloud_settings_error()),
        "get_credential" => Err(HostError::new(
            "forbidden_caller",
            "GitHub credentials are never exposed to callers.",
        )),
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

async fn ui_action<H: Host>(host: &H, request: UiActionReq) -> Result<UiActionRes, HostError> {
    match request.action_id.as_str() {
        "cloud_retry" => {
            write::emit_state_ui(host).await;
            ui_result(Ok(Value::Null))
        }
        "cloud_connect" | "cloud_disconnect" | "cloud_reset" => {
            account_action(host, &request.action_id, &request.payload).await
        }
        "cloud_connect_gh_cli" => connect_gh_cli(host, &request.payload).await,
        "cloud_device_start"
        | "cloud_device_poll"
        | "cloud_device_cancel"
        | "cloud_check_installation" => {
            device_action(host, &request.action_id, &request.payload).await
        }
        "cloud_device_open" => open_url(host, &request.payload).await,
        "cloud_set_policy" => cloud_set_policy(host, &request.payload).await,
        "cloud_set_git_identity" | "cloud_reset_git_identity" => {
            set_git_identity_action(host, &request.action_id, &request.payload).await
        }
        "cloud_set_coauthor_commits" => set_coauthor_action(host, &request.payload).await,
        _ => policy_action(host, request).await,
    }
}

fn identity_field(payload: &Value, key: &str, field: &str) -> Option<String> {
    payload
        .get(key)
        .and_then(Value::as_str)
        .or_else(|| {
            payload
                .get("fields")
                .and_then(|fields| fields.get(field))
                .and_then(Value::as_str)
        })
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

async fn set_git_identity_action<H: Host>(
    host: &H,
    action: &str,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let (Some(policy_revision), Some(identity_revision)) = (
        payload["expected_policy_revision"].as_u64(),
        payload["expected_git_identity_revision"].as_u64(),
    ) else {
        return Ok(failed("Refresh GitHub settings and try again."));
    };
    let generation = payload["expected_generation"].as_u64();
    let (git_name, git_email) = if action == "cloud_reset_git_identity" {
        (None, None)
    } else {
        (
            identity_field(payload, "git_name", "github-git-name"),
            identity_field(payload, "git_email", "github-git-email"),
        )
    };
    let result = crate::cloud::set_git_identity(
        host,
        GithubAuthoritySetGitIdentityReq {
            git_name,
            git_email,
            expected_generation: generation,
            expected_policy_revision: policy_revision,
            expected_git_identity_revision: identity_revision,
        },
    )
    .await;
    crate::cloud::emit_invalidation(host).await;
    write::emit_state_ui(host).await;
    ui_result(result.and_then(|view| encode(&view)))
}

async fn set_coauthor_action<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let (
        Some(generation),
        Some(policy_revision),
        Some(identity_revision),
        Some(coauthor_commits),
    ) = (
        payload["expected_generation"].as_u64(),
        payload["expected_policy_revision"].as_u64(),
        payload["expected_git_identity_revision"].as_u64(),
        payload["checked"]
            .as_bool()
            .or_else(|| payload["coauthor_commits"].as_bool().map(|value| !value)),
    )
    else {
        return Ok(failed("Refresh GitHub settings and try again."));
    };
    let result = crate::cloud::set_coauthor(
        host,
        GithubAuthoritySetCoauthorReq {
            coauthor_commits,
            expected_generation: Some(generation),
            expected_policy_revision: policy_revision,
            expected_git_identity_revision: identity_revision,
        },
    )
    .await;
    crate::cloud::emit_invalidation(host).await;
    write::emit_state_ui(host).await;
    ui_result(result.and_then(|view| encode(&view)))
}

async fn policy_action<H: Host>(host: &H, request: UiActionReq) -> Result<UiActionRes, HostError> {
    match request.action_id.as_str() {
        "cloud_set_repo_policy" | "cloud_delete_repo_policy" => {
            repositories::action(host, &request.action_id, request.payload).await
        }
        "cloud_clear_thread_grants" => {
            let mut result = cloud_set_policy(host, &request.payload).await?;
            if result.ok {
                result.message = Some("Remembered approvals cleared".to_owned());
            }
            Ok(result)
        }
        "set_write_policy" => set_write_policy(host, &request.payload).await,
        "reset_write_grants" => {
            write::reset_grants(host, &request.payload).await?;
            let message = "GitHub now asks before writing by default";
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
    write::set_policy(host, policy, payload).await?;
    let message = match policy {
        WritePolicy::FullAccess => "GitHub now allows writes by default",
        WritePolicy::Ask => "GitHub now asks before writing by default",
        WritePolicy::ReadOnly => "GitHub is now read only by default",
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
    crate::cloud::account(host).await
}

async fn account_action<H: Host>(
    host: &H,
    action: &str,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let (Some(generation), Some(revision)) = (
        payload["expected_generation"].as_u64(),
        payload["expected_policy_revision"].as_u64(),
    ) else {
        return Ok(failed("Refresh GitHub settings and try again."));
    };
    let mut body = json!({"expected_generation":generation,"expected_policy_revision":revision});
    if action == "cloud_connect" {
        let token = payload
            .get("token")
            .or_else(|| {
                payload
                    .get("fields")
                    .and_then(|fields| fields.get("github-cloud-token"))
            })
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let Some(token) = token else {
            return Ok(failed("Enter a GitHub access token"));
        };
        body["token"] = json!(token);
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
    }
    let method = action.trim_start_matches("cloud_");
    let result = crate::cloud::call(host, method, body)
        .await
        .and_then(crate::cloud::decode_view);
    if let Ok(view) = &result {
        client::register_account(host, &crate::cloud::status_from_view(view)).await;
    }
    crate::cloud::emit_invalidation(host).await;
    write::emit_state_ui(host).await;
    ui_result(result.and_then(|view| encode(&view)))
}

async fn device_action<H: Host>(
    host: &H,
    action: &str,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let (Some(generation), Some(revision)) = (
        payload["expected_generation"].as_u64(),
        payload["expected_policy_revision"].as_u64(),
    ) else {
        return Ok(failed("Refresh GitHub settings and try again."));
    };
    let method = action.trim_start_matches("cloud_");
    let body = json!({
        "expected_generation": generation,
        "expected_policy_revision": revision
    });
    let result = crate::cloud::call(host, method, body)
        .await
        .and_then(crate::cloud::decode_view);
    if let Ok(view) = &result {
        client::register_account(host, &crate::cloud::status_from_view(view)).await;
    }
    crate::cloud::emit_invalidation(host).await;
    write::emit_state_ui(host).await;
    ui_result(result.and_then(|view| encode(&view)))
}

async fn open_url<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let Some(url) = payload
        .get("url")
        .and_then(Value::as_str)
        .filter(|value| value.starts_with("https://github.com/"))
    else {
        return Ok(failed("Invalid GitHub sign-in URL"));
    };
    let req = nacho_contracts::browser_auth::OpenUrlReq {
        url: url.to_owned(),
    };
    let result = call_json::<_, _, nacho_contracts::browser_auth::OpenUrlRes>(
        host,
        services::BROWSER_AUTH,
        "open_url",
        &req,
    )
    .await
    .map(|_| Value::Null);
    ui_result(result)
}

async fn connect_gh_cli<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    if host.cloud() {
        return Ok(failed(
            "GitHub CLI import is only available in the desktop app.",
        ));
    }
    let token = match client::discover_gh_cli_token(host).await {
        Ok(token) => token,
        Err(error) => return Ok(failed(&error.message)),
    };
    let mut request = payload.clone();
    if let Some(object) = request.as_object_mut() {
        object.insert("token".to_owned(), json!(token));
        object.insert("auth_mode".to_owned(), json!("token"));
    }
    account_action(host, "cloud_connect", &request).await
}

async fn cloud_set_policy<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let Some(policy) = payload
        .get("policy")
        .and_then(Value::as_str)
        .and_then(nacho_contracts::github::GithubCloudWritePolicy::parse)
    else {
        return Ok(failed("Invalid GitHub access level"));
    };
    let Some(revision) = payload["expected_policy_revision"].as_u64() else {
        return Ok(failed("Refresh GitHub settings before changing access."));
    };
    let Some(generation) = payload["expected_generation"].as_u64() else {
        return Ok(failed("Refresh GitHub settings before changing access."));
    };
    let result = crate::cloud::set_policy(host, policy, revision, Some(generation))
        .await
        .and_then(|v| encode(&v));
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
        return encode(
            &write::cloud_push_intent(host, decode::<CloudPushIntentReq>(input)?).await?,
        );
    }
    if method == "cloud_git_account" {
        let view = crate::cloud::account(host).await?;
        return encode(&crate::cloud::runtime_auth_from_view(&view));
    }
    encode(&write::cloud_git_finish(host, decode::<CloudGitFinishReq>(input)?).await?)
}

async fn listener(
    host: &impl Host,
    caller: Option<&str>,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    if caller != Some("nacho.automations") {
        return Err(HostError::new(
            "forbidden_caller",
            "Managed listeners require the automations plugin",
        ));
    }
    if method == "submit_listener" {
        let req: InvokeToolReq = decode(input)?;
        return encode(
            &write::submit_tool(
                host,
                &req.session_id,
                "github_listener",
                req.invocation,
                req.arguments,
            )
            .await?,
        );
    }
    crate::cloud::call(host, method, input).await
}

pub(crate) mod attachments;
mod commands;
mod plugins;
mod turns;

use nacho_contracts::projects::{AddProjectReq, ProjectInfo, SelectProjectReq};
use nacho_contracts::providers::{
    ProviderStateRes, SaveProviderReq, SelectModelReq, SetPermissionModeReq, SetReasoningReq, TestProviderReq,
    TestProviderRes,
};
use nacho_contracts::runtime::{SetDefaultRuntimeReq, SetThreadRuntimeReq};
use nacho_contracts::services;
use nacho_contracts::ui::{UiActionReq, UiActionRes};
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_json, call_void, decode, encode};
use crate::manifest::{ID, SERVICE};
use crate::providers;
use crate::render;
use crate::settings_page;
use crate::state::{self, StudioState};

use self::plugins::plugin_action;
use self::turns::{fork_session, open_file, quick_prompt, resume, send_prompt, stop_turn};

pub(crate) const PRIORITY: i32 = 100;

pub(crate) async fn mount<H: Host>(host: &H, scoped_invalidation: bool) -> Result<(), HostError> {
    let request = json!({
        "id": "nacho.ui.conversation.center-stage",
        "plugin_id": ID,
        "service": SERVICE,
        "slot": "center_stage",
        "priority": PRIORITY,
        "scoped_invalidation": scoped_invalidation
    });
    let _ = call_void(host, "service.ui.shell", "register_slot_provider", &request).await;
    Ok(())
}

pub(crate) async fn dispatch<H: Host>(
    host: &H,
    service: &str,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    if service != SERVICE {
        return Err(unknown(service, method));
    }
    match method {
        "render_ui" => render::render(host).await,
        "ui_action" => ui_action(host, decode(input)?).await,
        _ => Err(unknown(service, method)),
    }
}

async fn ui_action<H: Host>(host: &H, request: UiActionReq) -> Result<Value, HostError> {
    let response = match request.action_id.as_str() {
        "set_provider" | "save_provider" | "test_provider" | "refresh_models"
        | "sync_stale_models" | "clear_provider_key" | "set_model" | "set_reasoning"
        | "set_permission_mode" | "toggle_pin_model" => provider_action(host, &request).await?,
        "set_runtime" | "set_default_runtime" => runtime_action(host, &request).await?,
        "set_project" | "add_project" => project_action(host, &request).await?,
        "submit_workspace_folder" | "toggle_scope" | "reset_overrides" => {
            settings_page::action(host, request).await?
        }
        "set_artwork" => {
            let enabled = request.payload["checked"].as_bool().unwrap_or(true);
            update(host, |studio| {
                studio.preferences.insert("artwork".into(), json!(enabled));
            })
            .await?;
            done(json!({"artwork": enabled}))
        }
        "set_settings_tab" => set_settings_tab(host, &request.payload).await?,
        "send_prompt" | "send_quick_prompt" | "stop_turn" | "resume" | "fork_session" | "open_file" => {
            thread_action(host, &request).await?
        }
        "browse_plugins" | "set_plugin_search" | "set_plugin_filter" | "set_plugin_tab" | "set_plugin_category"
        | "toggle_plugin" | "unload_plugin" | "load_plugin_file" | "refresh_plugin_repos"
        | "add_plugin_repo" | "remove_plugin_repo" | "toggle_plugin_repo"
        | "install_repo_plugin" | "update_all_plugins"
        | "revert_plugin" | "start_plugin_repo_auth" | "poll_plugin_repo_auth"
        | "cancel_plugin_repo_auth" | "sign_out_plugin_repo" | "open_repo_auth_url" => {
            plugin_action(host, &request).await?
        }
        other => failed(format!("unsupported action {other}")),
    };
    encode(&response)
}


async fn provider_action<H: Host>(
    host: &H,
    request: &UiActionReq,
) -> Result<UiActionRes, HostError> {
    match request.action_id.as_str() {
        "set_provider" => set_provider(host, &request.payload).await,
        "save_provider" => save_provider(host, &request.payload).await,
        "test_provider" => test_provider(host, &request.payload).await,
        "refresh_models" => refresh_models(host, &request.payload).await,
        "sync_stale_models" => sync_stale_models(host, &request.payload).await,
        "clear_provider_key" => clear_provider_key(host, &request.payload).await,
        "set_reasoning" => set_reasoning(host, &request.payload).await,
        "set_permission_mode" => set_permission_mode(host, &request.payload).await,
        "toggle_pin_model" => toggle_pin_model(host, &request.payload).await,
        _ => set_model(host, &request.payload).await,
    }
}

async fn runtime_action<H: Host>(
    host: &H,
    request: &UiActionReq,
) -> Result<UiActionRes, HostError> {
    if request.action_id == "set_default_runtime" {
        set_default_runtime(host, &request.payload).await
    } else {
        set_runtime(host, &request.payload).await
    }
}

async fn project_action<H: Host>(
    host: &H,
    request: &UiActionReq,
) -> Result<UiActionRes, HostError> {
    if request.action_id == "add_project" {
        add_project(host, &request.payload).await
    } else {
        set_project(host, &request.payload).await
    }
}

async fn thread_action<H: Host>(
    host: &H,
    request: &UiActionReq,
) -> Result<UiActionRes, HostError> {
    match request.action_id.as_str() {
        "send_prompt" => {
            if let Err(message) = attachments::validate(&request.payload) {
                return Ok(failed(message.into()));
            }
            send_prompt(host, &request.payload).await
        }
        "send_quick_prompt" => quick_prompt(host, &request.payload).await,
        "stop_turn" => stop_turn(host).await,
        "resume" => resume(host).await,
        "fork_session" => fork_session(host, &request.payload).await,
        _ => open_file(host, &request.payload).await,
    }
}


async fn set_settings_tab<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let Some(tab) = state::payload_string(payload, "tab") else {
        return Ok(failed("missing tab".to_owned()));
    };
    let normalized = resolve_settings_tab(host, &tab).await;
    let provider_id = state::payload_string(payload, "provider_id");
    update(host, |studio| {
        studio.settings_tab = normalized.clone();
        studio.active_view = "settings".to_owned();
        if let Some(id) = provider_id {
            studio.selected_provider_id = id;
        }
    })
    .await?;
    Ok(done(json!({ "settings_tab": normalized })))
}

async fn resolve_settings_tab<H: Host>(host: &H, tab: &str) -> String {
    settings_page::resolve_tab(host, tab).await
}

async fn set_provider<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let Some(provider_id) = state::payload_string(payload, "provider_id") else {
        return Ok(failed("missing provider_id".to_owned()));
    };
    let mut expanded = provider_id.clone();
    update(host, |studio| {
        if studio.selected_provider_id == provider_id {
            studio.selected_provider_id = state::NONE_SELECTED.to_owned();
            expanded = String::new();
        } else {
            studio.selected_provider_id = provider_id.clone();
        }
    })
    .await?;
    Ok(done(json!({ "provider_id": expanded })))
}

async fn toggle_pin_model<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let Some(provider_id) = state::payload_string(payload, "provider_id") else {
        return Ok(failed("missing provider_id".to_owned()));
    };
    let Some(model) = state::payload_string(payload, "model") else {
        return Ok(failed("missing model".to_owned()));
    };
    let pinned = state::toggle_pinned_model(host, &provider_id, &model).await?;
    state::emit_center_updated(host).await?;
    Ok(done(json!({
        "provider_id": provider_id,
        "model": model,
        "pinned": pinned
    })))
}

async fn sync_stale_models<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let req = match state::payload_string(payload, "provider_id")
        .filter(|id| !id.trim().is_empty())
    {
        Some(provider_id) => json!({ "provider_id": provider_id }),
        None => json!({}),
    };
    match host.call(services::PROVIDERS, "sync_stale_models", req).await {
        Ok(value) => {
            let changed = value
                .get("changed")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            if changed {
                state::emit_center_updated(host).await?;
            }
            Ok(done(json!({ "changed": changed })))
        }
        Err(error) => Ok(failure(error)),
    }
}

async fn refresh_models<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let provider_id = state::payload_string(payload, "provider_id")
        .filter(|id| !id.trim().is_empty());
    let req = match provider_id.as_deref() {
        Some(id) => json!({ "provider_id": id }),
        None => json!({}),
    };
    match host.call(services::PROVIDERS, "refresh_models", req).await {
        Ok(value) => {
            let (msg, data) = summarize_refresh_result(&value, provider_id.as_deref());
            state::emit_center_updated(host).await?;
            Ok(UiActionRes {
                ok: true,
                message: Some(msg),
                data,
            })
        }
        Err(error) => Ok(failure(error)),
    }
}

fn summarize_refresh_result(value: &Value, provider_id: Option<&str>) -> (String, Value) {
    let parsed = serde_json::from_value::<nacho_contracts::providers::ProviderStateRes>(
        value.clone(),
    )
    .ok();
    if let Some(id) = provider_id {
        let (label, count) = parsed
            .and_then(|state| {
                state
                    .providers
                    .into_iter()
                    .find(|p| p.id == id)
                    .map(|p| (p.label, p.models.len()))
            })
            .unwrap_or_else(|| (id.to_owned(), 0));
        return (
            format!("Synced {count} models for {label}."),
            json!({ "provider_id": id, "count": count }),
        );
    }
    let (provider_count, model_count) = parsed
        .map(|state| {
            state
                .providers
                .into_iter()
                .filter(|p| p.key_source != nacho_contracts::providers::KeySource::Missing)
                .fold((0_usize, 0_usize), |(providers, models), p| {
                    (providers + 1, models + p.models.len())
                })
        })
        .unwrap_or((0, 0));
    let noun = if provider_count == 1 {
        "provider"
    } else {
        "providers"
    };
    (
        format!("Synced {model_count} models across {provider_count} {noun}."),
        json!({ "providers": provider_count, "count": model_count }),
    )
}

fn provider_id_from_payload(payload: &Value) -> Option<String> {
    state::payload_string(payload, "provider_id").or_else(|| {
        let field_id = state::payload_string(payload, "field_id")?;
        field_id
            .strip_prefix("provider_api_key_")
            .or_else(|| field_id.strip_prefix("provider_base_url_"))
            .map(str::to_owned)
    })
}

fn save_request_from_payload(
    provider_id: &str,
    model: Option<String>,
    payload: &Value,
) -> SaveProviderReq {
    let key_field = format!("provider_api_key_{provider_id}");
    let url_field = format!("provider_base_url_{provider_id}");
    let field_id = state::payload_string(payload, "field_id");
    let direct_key = field_id
        .as_deref()
        .filter(|id| *id == key_field)
        .and_then(|_| state::payload_text(payload, "value"));
    let direct_url = field_id
        .as_deref()
        .filter(|id| *id == url_field)
        .and_then(|_| state::payload_text(payload, "value"));
    SaveProviderReq {
        provider_id: provider_id.to_owned(),
        model,
        api_key: field(payload, &key_field)
            .or_else(|| field(payload, "provider_api_key"))
            .or(direct_key),
        base_url: field(payload, &url_field)
            .or_else(|| field(payload, "provider_base_url"))
            .or(direct_url),
        account_id: None,
    }
}

async fn save_provider<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let Some(provider_id) = provider_id_from_payload(payload) else {
        return Ok(failed("missing provider_id".to_owned()));
    };
    let view = providers::load_for_session(host, &provider_id, None).await;
    let model = view.selected.as_ref().and_then(|provider| {
        if provider.id == view.state.active_provider_id && !view.state.active_model.is_empty() {
            Some(view.state.active_model.clone())
        } else {
            provider.models.first().cloned()
        }
    });
    let request = save_request_from_payload(&provider_id, model, payload);
    match call_json::<_, _, Value>(host, services::PROVIDERS, "save_provider", &request).await {
        Ok(value) => {
            let banner = connected_banner(&value, &provider_id);
            update(host, |studio| {
                studio.selected_provider_id = provider_id.clone();
                studio.status_banner = Some(banner);
            })
            .await?;
            Ok(done(json!({ "provider_id": provider_id })))
        }
        Err(error) => {
            let res = failure(error);
            let msg = res.message.clone();
            let _ = update(host, |studio| studio.status_banner = msg).await;
            Ok(res)
        }
    }
}

fn connected_banner(value: &Value, provider_id: &str) -> String {
    let parsed = serde_json::from_value::<nacho_contracts::providers::ProviderStateRes>(
        value.clone(),
    )
    .ok();
    let Some(provider) = parsed.and_then(|state| {
        state
            .providers
            .into_iter()
            .find(|preset| preset.id == provider_id)
    }) else {
        return format!("Connected {provider_id}.");
    };
    let count = provider.models.len();
    if count > 0 {
        format!("Connected {} — {count} models loaded.", provider.label)
    } else {
        format!("Connected {}.", provider.label)
    }
}

async fn test_provider<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let Some(provider_id) = state::payload_string(payload, "provider_id") else {
        return Ok(failed("missing provider_id".to_owned()));
    };
    let request = TestProviderReq {
        provider_id,
        model: None,
        account_id: None,
    };
    match call_json::<_, _, TestProviderRes>(
        host,
        services::PROVIDERS,
        "test_provider",
        &request,
    )
    .await
    {
        Ok(response) => {
            let banner = response.message.clone();
            let _ = update(host, |studio| studio.status_banner = Some(banner)).await;
            if response.ok {
                Ok(done(json!({ "message": response.message })))
            } else {
                Ok(failed(response.message))
            }
        }
        Err(error) => {
            let res = failure(error);
            let msg = res.message.clone();
            let _ = update(host, |studio| studio.status_banner = msg).await;
            Ok(res)
        }
    }
}

async fn clear_provider_key<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let Some(provider_id) = state::payload_string(payload, "provider_id") else {
        return Ok(failed("missing provider_id".to_owned()));
    };
    let view = providers::load_for_session(host, &provider_id, None).await;
    let label = view
        .selected
        .as_ref()
        .filter(|preset| preset.id == provider_id)
        .map_or(provider_id.as_str(), |preset| preset.label.as_str())
        .to_owned();
    let request = json!({ "provider_id": &provider_id });
    if host
        .call(services::PROVIDERS, "clear_key", request)
        .await
        .is_ok()
    {
        let _ = update(host, |studio| {
            studio.selected_provider_id = state::NONE_SELECTED.to_owned();
            studio.status_banner = Some(format!("Disconnected {label}."));
        })
        .await;
        return Ok(done(json!({ "cleared": provider_id })));
    }
    Ok(failed("Could not disconnect provider.".to_owned()))
}

async fn selection_session<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<Option<String>, HostError> {
    match payload.get("session_id") {
        None => Ok(state::load(host).await?.selected_session_id),
        Some(Value::Null) => Ok(None),
        Some(Value::String(id)) if !id.trim().is_empty() => Ok(Some(id.clone())),
        Some(_) => Err(HostError::new(
            "invalid_session",
            "Invalid thread selection",
        )),
    }
}

async fn persist_selection<H: Host>(
    host: &H,
    session_id: Option<&str>,
    selected: ProviderStateRes,
) -> Result<UiActionRes, HostError> {
    if let Some(id) = session_id {
        providers::save_thread_model(
            host,
            id,
            &selected.active_provider_id,
            &selected.active_model,
            selected.active_reasoning_effort,
        )
        .await?;
    }
    update(host, |studio| {
        studio.selected_provider_id = selected.active_provider_id
    })
    .await?;
    Ok(done(json!({
        "model": selected.active_model,
        "reasoning_effort": selected.active_reasoning_effort,
    })))
}

async fn select_default<H: Host>(
    host: &H,
    request: &SelectModelReq,
) -> Result<ProviderStateRes, HostError> {
    let selected: ProviderStateRes =
        call_json(host, services::PROVIDERS, "select_model", request).await?;
    if request.reasoning_effort.is_none() && selected.active_reasoning_effort.is_some() {
        let auto = SetReasoningReq {
            reasoning_effort: None,
        };
        return call_json(host, services::PROVIDERS, "set_reasoning", &auto).await;
    }
    Ok(selected)
}

async fn set_model<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let Some(provider_id) = state::payload_string(payload, "provider_id") else {
        return Ok(failed("missing provider_id".to_owned()));
    };
    let Some(model) = state::payload_string(payload, "model") else {
        return Ok(failed("missing model".to_owned()));
    };
    let session = selection_session(host, payload).await?;
    let reasoning_effort = if payload.get("reasoning_effort").is_some() {
        decode::<SetReasoningReq>(payload.clone())?.reasoning_effort
    } else {
        providers::thread_state(host, session.as_deref())
            .await?
            .active_reasoning_effort
    };
    let request = SelectModelReq {
        provider_id,
        model,
        reasoning_effort,
        account_id: None,
    };
    let selected = select_default(host, &request).await?;
    persist_selection(host, session.as_deref(), selected).await
}

async fn set_reasoning<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let request: SetReasoningReq = decode(payload.clone())?;
    let session = selection_session(host, payload).await?;
    let choice = match session.as_deref() {
        Some(id) => providers::load_thread_model(host, id).await?,
        None => None,
    };
    let global = providers::get_state(host).await;
    let selected = if let Some(choice) = choice
        && (choice.provider_id != global.active_provider_id || choice.model != global.active_model)
    {
        select_default(
            host,
            &SelectModelReq {
                provider_id: choice.provider_id,
                model: choice.model,
                reasoning_effort: request.reasoning_effort,
                account_id: None,
            },
        )
        .await?
    } else {
        call_json(host, services::PROVIDERS, "set_reasoning", &request).await?
    };
    persist_selection(host, session.as_deref(), selected).await
}

async fn set_permission_mode<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let request: SetPermissionModeReq = serde_json::from_value(payload.clone())
        .map_err(|error| HostError::new("decode", error.to_string()))?;
    call_json::<_, _, Value>(host, services::PROVIDERS, "set_permission_mode", &request).await?;
    state::emit_center_updated(host).await?;
    Ok(done(json!({ "mode": request.mode })))
}

async fn set_runtime<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let Some(runtime_id) = state::payload_string(payload, "runtime_id") else {
        return Ok(failed("missing runtime_id".to_owned()));
    };
    set_default_runtime_id(host, &runtime_id).await?;
    let studio = state::load(host).await?;
    if let Some(session_id) = studio.selected_session_id.as_deref() {
        let request = SetThreadRuntimeReq {
            session_id: session_id.to_owned(),
            runtime_id: runtime_id.clone(),
        };
        call_json::<_, _, Value>(host, services::RUNTIMES, "set_thread_runtime", &request).await?;
    }
    state::emit_updated(host).await?;
    Ok(done(json!({ "runtime_id": runtime_id })))
}

async fn set_default_runtime<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let Some(runtime_id) = state::payload_string(payload, "runtime_id") else {
        return Ok(failed("missing runtime_id".to_owned()));
    };
    set_default_runtime_id(host, &runtime_id).await?;
    state::emit_center_updated(host).await?;
    Ok(done(json!({ "runtime_id": runtime_id })))
}

async fn set_default_runtime_id<H: Host>(host: &H, runtime_id: &str) -> Result<(), HostError> {
    let request = SetDefaultRuntimeReq {
        runtime_id: runtime_id.to_owned(),
    };
    call_json::<_, _, Value>(host, services::RUNTIMES, "set_default", &request)
        .await
        .map(|_| ())
}

async fn set_project<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let project_id = payload
        .get("project_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_owned();
    let request = SelectProjectReq {
        project_id: project_id.clone(),
    };
    call_json::<_, _, Value>(host, services::PROJECTS, "select", &request).await?;
    let studio = state::load(host).await?;
    if let Some(session_id) = studio.selected_session_id.as_deref() {
        let bind = json!({
            "session_id": session_id,
            "project_id": project_id,
        });
        let _ = call_json::<_, _, Value>(host, services::PROJECTS, "bind_session", &bind).await;
    }
    state::emit_updated(host).await?;
    Ok(done(json!({ "project_id": project_id })))
}

async fn add_project<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let Some(path) = field(payload, "workspace_path")
        .or_else(|| state::payload_text(payload, "path"))
    else {
        return Ok(failed("workspace path is required".to_owned()));
    };
    let request = AddProjectReq {
        path,
        name: None,
        remote_url: None,
    };
    match call_json::<_, _, ProjectInfo>(host, services::PROJECTS, "add", &request).await {
        Ok(project) => {
            let select = SelectProjectReq {
                project_id: project.id.clone(),
            };
            let _ = call_json::<_, _, Value>(host, services::PROJECTS, "select", &select).await;
            state::emit_updated(host).await?;
            Ok(done(json!({ "project_id": project.id })))
        }
        Err(error) => Ok(failure(error)),
    }
}

pub(super) fn field(payload: &Value, key: &str) -> Option<String> {
    state::payload_field(payload, key).filter(|value| !value.trim().is_empty())
}


pub(super) async fn update<H: Host, F>(host: &H, change: F) -> Result<(), HostError>
where
    F: FnOnce(&mut StudioState),
{
    let mut studio = state::load(host).await?;
    change(&mut studio);
    state::save(host, &studio).await?;
    state::emit_updated(host).await
}

pub(super) fn done(data: Value) -> UiActionRes {
    UiActionRes {
        ok: true,
        message: None,
        data,
    }
}

pub(super) fn failed(message: String) -> UiActionRes {
    UiActionRes {
        ok: false,
        message: Some(message),
        data: Value::Null,
    }
}

pub(crate) fn clean_error_message(raw: &str) -> String {
    let mut current = raw.trim();
    while let Some(rest) = current.strip_prefix("plugin error [") {
        let Some((_, after)) = rest.split_once("]: ") else {
            break;
        };
        current = after.trim();
    }
    current.to_owned()
}

pub(super) fn failure(error: HostError) -> UiActionRes {
    let cleaned = clean_error_message(&error.message);
    let message = if error.code.is_empty() || error.code == "kernel" {
        cleaned
    } else {
        format!("{}: {cleaned}", error.code)
    };
    failed(message)
}

fn unknown(service: &str, method: &str) -> HostError {
    HostError::new(
        "unknown_method",
        format!("unsupported call {service}.{method}"),
    )
}
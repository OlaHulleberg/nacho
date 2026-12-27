pub(crate) mod attachments;
mod commands;
mod plugins;
mod turns;

use nacho_contracts::projects::SelectProjectReq;
use nacho_contracts::providers::{
    ProviderStateRes, SelectModelReq, SetPermissionModeReq, SetReasoningReq,
};
use nacho_contracts::runtime::{SetDefaultRuntimeReq, SetThreadRuntimeReq};
use nacho_contracts::services;
use nacho_contracts::ui::{UiActionReq, UiActionRes, UiClientRequest};
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_json, call_void, decode, encode};
use crate::manifest::{ID, SERVICE};
use crate::providers;
use crate::render;
use crate::settings_page;
use crate::state::{self, StudioState};

use self::plugins::plugin_action;
use self::turns::{fork_session, open_file, quick_prompt, send_prompt, stop_turn};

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
        "render_ui" => render::render(host, &input).await,
        "ui_action" => ui_action(host, decode(input)?).await,
        _ => Err(unknown(service, method)),
    }
}

async fn ui_action<H: Host>(
    host: &H,
    action: UiClientRequest<UiActionReq>,
) -> Result<Value, HostError> {
    let request = action.request;
    let response = match request.action_id.as_str() {
        "refresh_models"
        | "sync_stale_models"
        | "set_model"
        | "set_reasoning"
        | "set_service_tier"
        | "set_permission_mode"
        | "toggle_pin_model" => provider_action(host, &request).await?,
        "retry_history" => retry_history(host, &request.payload).await?,
        "load_older_history" => load_older_history_action(host, &request.payload).await?,
        "set_runtime" | "set_default_runtime" => runtime_action(host, &request).await?,
        "set_project" => set_project(host, &request.payload).await?,
        "download_file" | "open_download" => attachments::download(host, &request.payload).await,
        "refresh_devices" | "request_device_revoke" | "cancel_device_revoke" | "confirm_device_revoke"
        | "set_attachment_retention"
        | "submit_workspace_folder"
        | "submit_workspace_repo"
        | "request_workspace_removal"
        | "cancel_workspace_removal"
        | "confirm_workspace_removal"
        | "toggle_scope"
        | "reset_overrides"
        | "request_runtime_disconnect" | "cancel_runtime_disconnect" | "confirm_runtime_disconnect"
        | "request_account_sign_out"
        | "cancel_account_sign_out"
        | "confirm_account_sign_out" => {
            settings_page::action(host, request, action.client_context).await?
        }
        "set_artwork" => {
            let enabled = request.payload["checked"].as_bool().unwrap_or(true);
            update(host, |studio| {
                studio.preferences.insert("artwork".into(), json!(enabled));
            })
            .await?;
            done(json!({"artwork": enabled}))
        }
        "toggle_subagents_group" => toggle_subagents_group(host, &request.payload).await?,
        "set_settings_tab" => set_settings_tab(host, &request.payload).await?,
        "send_prompt" | "send_quick_prompt" | "stop_turn" | "fork_session" | "open_file"
        | "followup_edit" | "followup_remove" | "followup_clear" | "followup_set_mode"
        | "followup_set_paused" | "followup_move_up" | "followup_move_down" | "followup_reorder" => {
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


async fn load_older_history_action<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let sid = payload["session_id"].as_str().unwrap_or_default();
    let before_seq = payload["before_seq"].as_u64().unwrap_or(0);
    if !sid.is_empty()
        && before_seq > 1
        && let Some(earliest) = crate::chat::load_older_history(host, sid, before_seq).await
    {
        state::emit_center_updated(host).await?;
        return Ok(done(json!({ "changed": true, "earliest_seq": earliest })));
    }
    Ok(done(json!({ "changed": false })))
}

async fn provider_action<H: Host>(
    host: &H,
    request: &UiActionReq,
) -> Result<UiActionRes, HostError> {
    match request.action_id.as_str() {
        "refresh_models" => refresh_models(host, &request.payload).await,
        "sync_stale_models" => sync_stale_models(host, &request.payload).await,
        "set_reasoning" => set_reasoning(host, &request.payload).await,
        "set_service_tier" => set_service_tier(host, &request.payload).await,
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
        "stop_turn" => stop_turn(host, &request.payload).await,
        "fork_session" => fork_session(host, &request.payload).await,
        "followup_edit" | "followup_remove" | "followup_clear" | "followup_set_mode"
        | "followup_set_paused" | "followup_move_up" | "followup_move_down" | "followup_reorder" => {
            turns::followup_action(host, request).await
        }
        _ => open_file(host, &request.payload).await,
    }
}


async fn toggle_subagents_group<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let Some(key) = state::payload_string(payload, "key").filter(|key| !key.trim().is_empty())
    else {
        return Ok(failed("missing group key".to_owned()));
    };
    let expanded = crate::events::subagents::toggle_expanded_persisted(host, &key).await?;
    state::emit_center_updated(host).await?;
    Ok(done(json!({ "key": key, "expanded": expanded })))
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
        let model = providers::ThreadModel {
            provider_id: selected.active_provider_id.clone(),
            model: selected.active_model.clone(),
            reasoning_effort: selected.active_reasoning_effort,
            reasoning_effort_value: selected.active_reasoning_effort_value.clone(),
            service_tier: selected.active_service_tier.clone(),
        };
        providers::save_thread_model(host, id, &model).await?;
    }
    update(host, |studio| {
        studio.selected_provider_id = selected.active_provider_id
    })
    .await?;
    Ok(done(json!({
        "model": selected.active_model,
        "reasoning_effort": selected.active_reasoning_effort,
        "reasoning_effort_value": selected.active_reasoning_effort_value,
        "service_tier": selected.active_service_tier,
    })))
}

async fn select_default<H: Host>(
    host: &H,
    request: &SelectModelReq,
) -> Result<ProviderStateRes, HostError> {
    let selected: ProviderStateRes =
        call_json(host, services::PROVIDERS, "select_model", request).await?;
    if request.reasoning_effort.is_none()
        && request.reasoning_effort_value.is_none()
        && (selected.active_reasoning_effort.is_some()
            || selected.active_reasoning_effort_value.is_some())
    {
        let auto = SetReasoningReq {
            reasoning_effort: None,
            reasoning_effort_value: None,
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
    let state = providers::thread_state(host, session.as_deref()).await?;
    let service_tier = state.active_service_tier.filter(|_| {
        state.active_provider_id == provider_id && state.active_model == model
    });
    let (reasoning_effort, reasoning_effort_value) = if payload.get("reasoning_effort").is_some()
        || payload.get("reasoning_effort_value").is_some()
    {
        let request = decode::<SetReasoningReq>(payload.clone())?;
        (request.reasoning_effort, request.reasoning_effort_value)
    } else {
        (
            state.active_reasoning_effort,
            state.active_reasoning_effort_value,
        )
    };
    let request = SelectModelReq {
        provider_id,
        model,
        reasoning_effort,
        reasoning_effort_value,
        service_tier,
        account_id: None,
    };
    let selected = select_default(host, &request).await?;
    persist_selection(host, session.as_deref(), selected).await
}

async fn set_service_tier<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let session = selection_session(host, payload).await?;
    let mut selected = providers::thread_state(host, session.as_deref()).await?;
    let tier = state::payload_string(payload, "service_tier");
    if !selected.ready
        || payload["provider_id"] != selected.active_provider_id
        || payload["model"] != selected.active_model
        || !providers::service_tiers(&selected)
            .iter()
            .any(|t| Some(&t.id) == tier.as_ref())
    {
        return Ok(failed(
            "Speed unavailable. Refresh models and try again.".into(),
        ));
    }
    if session.is_some() {
        selected.active_service_tier = tier;
    } else {
        let request = SelectModelReq {
            provider_id: selected.active_provider_id,
            model: selected.active_model,
            account_id: selected.active_account_id,
            reasoning_effort: selected.active_reasoning_effort,
            reasoning_effort_value: selected.active_reasoning_effort_value,
            service_tier: tier,
        };
        selected = select_default(host, &request).await?;
    }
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
    let mut selected = if let Some(choice) = &choice
        && (choice.provider_id != global.active_provider_id || choice.model != global.active_model)
    {
        select_default(
            host,
            &SelectModelReq {
                provider_id: choice.provider_id.clone(),
                model: choice.model.clone(),
                service_tier: None,
                reasoning_effort: request.reasoning_effort,
                reasoning_effort_value: request.reasoning_effort_value,
                account_id: None,
            },
        )
        .await?
    } else {
        call_json(host, services::PROVIDERS, "set_reasoning", &request).await?
    };
    if let Some(choice) = choice {
        selected.active_service_tier = choice.service_tier;
    }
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
    let studio = state::load(host).await?;
    if studio.selected_session_id.is_none() {
        let projects = crate::projects::load(host, None).await;
        let target = crate::runtime::resolve(&crate::runtime::list(host).await, &runtime_id);
        if !crate::runtime::runtime_can_open(&target, projects.active.as_ref()) {
            return Ok(failed(
                "This runtime cannot open the selected workspace.".into(),
            ));
        }
    }
    set_default_runtime_id(host, &runtime_id).await?;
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

async fn retry_history(host: &impl Host, payload: &Value) -> Result<UiActionRes, HostError> {
    if let Some(id) = payload["session_id"].as_str() {
        host.emit(
            nacho_contracts::topics::UI_UPDATED,
            json!({"kind":"retry_history","session_id":id}),
        )
        .await?;
    }
    state::emit_center_updated(host).await?;
    Ok(done(Value::Null))
}

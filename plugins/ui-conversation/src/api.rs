use nacho_contracts::agent::{ResumeReq, RunTurnReq, TurnRes};
use nacho_contracts::llm::ImageAttachment;
use nacho_contracts::projects::{AddProjectReq, ProjectInfo, SelectProjectReq};
use nacho_contracts::protocol::{PluginLoadFileReq, PluginToggleReq, PluginUnloadReq};
use nacho_contracts::providers::{
    SaveProviderReq, SelectModelReq, SetReasoningReq, TestProviderReq, TestProviderRes,
};
use nacho_contracts::runtime::{SetDefaultRuntimeReq, SetThreadRuntimeReq};
use nacho_contracts::services;
use nacho_contracts::session::{CreateSessionReq, ForkSessionReq, ListSessionsRes, SessionMeta};
use nacho_contracts::swarm::SwarmTitleReq;
use nacho_contracts::tools::CancelTurnReq;
use nacho_contracts::ui::{RegisterUiProviderReq, UiActionReq, UiActionRes, UiSlot};
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_json, call_void, decode, encode};
use crate::manifest::{ID, SERVICE};
use crate::nodes::hash_id;
use crate::projects;
use crate::providers;
use crate::render;
use crate::runtime;
use crate::state::{self, StudioState};

pub(crate) const PRIORITY: i32 = 100;

pub(crate) async fn mount<H: Host>(host: &H) -> Result<(), HostError> {
    let request = RegisterUiProviderReq {
        id: "nacho.ui.conversation.center-stage".to_owned(),
        plugin_id: ID.to_owned(),
        service: SERVICE.to_owned(),
        slot: UiSlot::Named {
            name: "center_stage".to_owned(),
        },
        priority: PRIORITY,
    };
    let _ = call_void(host, services::UI, "register_provider", &request).await;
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
        | "clear_provider_key" | "set_model" | "set_reasoning" | "toggle_pin_model" => {
            provider_action(host, &request).await?
        }
        "set_runtime" | "set_default_runtime" => runtime_action(host, &request).await?,
        "set_project" | "add_project" => project_action(host, &request).await?,
        "set_settings_tab" => set_settings_tab(host, &request.payload).await?,
        "send_prompt" | "send_quick_prompt" | "stop_turn" | "resume" | "fork_session"
        | "open_file" => thread_action(host, &request).await?,
        "set_plugin_search" | "set_plugin_filter" | "set_plugin_tab" | "set_plugin_category"
        | "toggle_plugin" | "unload_plugin" | "load_plugin_file" | "refresh_plugin_repos"
        | "add_plugin_repo" | "remove_plugin_repo" | "toggle_plugin_repo"
        | "set_plugin_auto_update" | "install_repo_plugin" | "update_all_plugins"
        | "revert_plugin" | "start_plugin_repo_auth" | "poll_plugin_repo_auth"
        | "cancel_plugin_repo_auth" | "sign_out_plugin_repo" | "open_repo_auth_url" => {
            plugin_action(host, &request).await?
        }
        other => failed(format!("unsupported action {other}")),
    };
    encode(&response)
}

async fn plugin_action<H: Host>(
    host: &H,
    request: &UiActionReq,
) -> Result<UiActionRes, HostError> {
    match request.action_id.as_str() {
        "set_plugin_search" => set_plugin_search(host, &request.payload).await,
        "set_plugin_filter" => set_plugin_filter(host, &request.payload).await,
        "set_plugin_tab" => set_plugin_tab(host, &request.payload).await,
        "set_plugin_category" => set_plugin_category(host, &request.payload).await,
        "toggle_plugin" => toggle_plugin(host, &request.payload).await,
        "load_plugin_file" => load_plugin_file(host, &request.payload).await,
        "unload_plugin" => unload_plugin(host, &request.payload).await,
        _ => plugin_repo_action(host, request).await,
    }
}

async fn plugin_repo_action<H: Host>(
    host: &H,
    request: &UiActionReq,
) -> Result<UiActionRes, HostError> {
    match request.action_id.as_str() {
        "refresh_plugin_repos" => refresh_plugin_repos(host, &request.payload).await,
        "add_plugin_repo" => add_plugin_repo(host, &request.payload).await,
        "remove_plugin_repo" => remove_plugin_repo(host, &request.payload).await,
        "toggle_plugin_repo" => toggle_plugin_repo(host, &request.payload).await,
        "set_plugin_auto_update" => set_plugin_auto_update(host, &request.payload).await,
        "install_repo_plugin" => install_repo_plugin(host, &request.payload).await,
        "update_all_plugins" => update_all_plugins(host).await,
        "revert_plugin" => revert_plugin(host, &request.payload).await,
        _ => plugin_repo_auth_action(host, request).await,
    }
}

async fn plugin_repo_auth_action<H: Host>(
    host: &H,
    request: &UiActionReq,
) -> Result<UiActionRes, HostError> {
    match request.action_id.as_str() {
        "start_plugin_repo_auth" => start_plugin_repo_auth(host, &request.payload).await,
        "poll_plugin_repo_auth" => poll_plugin_repo_auth(host, &request.payload).await,
        "cancel_plugin_repo_auth" => cancel_plugin_repo_auth(host, &request.payload).await,
        "sign_out_plugin_repo" => sign_out_plugin_repo(host, &request.payload).await,
        _ => open_repo_auth_url(host, &request.payload).await,
    }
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
        "clear_provider_key" => clear_provider_key(host, &request.payload).await,
        "set_reasoning" => set_reasoning(host, &request.payload).await,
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
        "send_prompt" => send_prompt(host, &request.payload).await,
        "send_quick_prompt" => quick_prompt(host, &request.payload).await,
        "stop_turn" => stop_turn(host).await,
        "resume" => resume(host).await,
        "fork_session" => fork_session(host, &request.payload).await,
        _ => open_file(host, &request.payload).await,
    }
}

async fn set_plugin_search<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let mut view = state::load_plugins_view(host).await;
    view.query = state::payload_text(payload, "query").unwrap_or_default();
    state::save_plugins_view(host, &view).await?;
    state::emit_updated(host).await?;
    Ok(done(json!({ "query": view.query })))
}

async fn set_plugin_filter<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let Some(filter) = state::payload_string(payload, "filter") else {
        return Ok(failed("missing filter".to_owned()));
    };
    let normalized = match filter.as_str() {
        "active" => "active",
        "inactive" => "inactive",
        _ => "all",
    };
    let mut view = state::load_plugins_view(host).await;
    view.filter = normalized.to_owned();
    state::save_plugins_view(host, &view).await?;
    state::emit_updated(host).await?;
    Ok(done(json!({ "filter": normalized })))
}

async fn set_plugin_tab<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let tab = match state::payload_string(payload, "tab").as_deref() {
        Some("browse") => "browse",
        Some("repos") => "repos",
        _ => "installed",
    };
    let mut view = state::load_plugins_view(host).await;
    view.tab = tab.to_owned();
    state::save_plugins_view(host, &view).await?;
    state::emit_updated(host).await?;
    Ok(done(json!({ "tab": tab })))
}

async fn set_plugin_category<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let cat = state::payload_string(payload, "category").unwrap_or_else(|| "all".to_owned());
    let mut view = state::load_plugins_view(host).await;
    view.category = cat.clone();
    state::save_plugins_view(host, &view).await?;
    state::emit_updated(host).await?;
    Ok(done(json!({ "category": cat })))
}

async fn call_plugin_repos<H: Host>(
    host: &H,
    method: &str,
    input: Value,
    ok_banner: &str,
) -> Result<UiActionRes, HostError> {
    match host.call(services::PLUGIN_REPOS, method, input).await {
        Ok(data) => {
            let msg = ok_banner.to_owned();
            let _ = update(host, |studio| studio.status_banner = Some(msg)).await;
            Ok(done(data))
        }
        Err(error) => {
            let res = failure(error);
            let msg = res.message.clone();
            let _ = update(host, |studio| studio.status_banner = msg).await;
            Ok(res)
        }
    }
}

async fn refresh_plugin_repos<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let repo_id = state::payload_string(payload, "repo_id");
    call_plugin_repos(
        host,
        "refresh_repos",
        json!({ "repo_id": repo_id }),
        "Synced plugin repositories.",
    )
    .await
}

async fn add_plugin_repo<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let url = field(payload, "repo_add_url")
        .or_else(|| state::payload_text(payload, "url"))
        .unwrap_or_default();
    if url.trim().is_empty() {
        let _ = update(host, |studio| {
            studio.status_banner = Some("Enter a repository URL to add.".to_owned());
        })
        .await;
        return Ok(failed("missing url".to_owned()));
    }
    let fingerprint = field(payload, "repo_add_fingerprint")
        .or_else(|| state::payload_string(payload, "fingerprint"));
    call_plugin_repos(
        host,
        "add_repo",
        json!({ "url": url, "fingerprint": fingerprint }),
        "Connected repository and verified Ed25519 signature.",
    )
    .await
}

async fn remove_plugin_repo<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let Some(repo_id) = state::payload_string(payload, "repo_id") else {
        return Ok(failed("missing repo_id".to_owned()));
    };
    call_plugin_repos(
        host,
        "remove_repo",
        json!({ "repo_id": repo_id }),
        "Removed repository.",
    )
    .await
}

async fn toggle_plugin_repo<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let Some(repo_id) = state::payload_string(payload, "repo_id") else {
        return Ok(failed("missing repo_id".to_owned()));
    };
    let enabled = payload
        .get("checked")
        .or_else(|| payload.get("enabled"))
        .and_then(Value::as_bool)
        .unwrap_or(true);
    call_plugin_repos(
        host,
        "toggle_repo",
        json!({ "repo_id": repo_id, "enabled": enabled }),
        "Updated repository.",
    )
    .await
}

async fn set_plugin_auto_update<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let enabled = payload
        .get("checked")
        .or_else(|| payload.get("enabled"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    call_plugin_repos(
        host,
        "set_auto_update",
        json!({ "enabled": enabled }),
        "Saved auto-update preference.",
    )
    .await
}

async fn install_repo_plugin<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let Some(plugin_id) = state::payload_string(payload, "plugin_id") else {
        return Ok(failed("missing plugin_id".to_owned()));
    };
    let repo_id = state::payload_string(payload, "repo_id");
    call_plugin_repos(
        host,
        "install_plugin",
        json!({ "plugin_id": plugin_id, "repo_id": repo_id }),
        "Verified SHA-256 and loaded plugin live.",
    )
    .await
}

async fn update_all_plugins<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    call_plugin_repos(
        host,
        "update_all",
        Value::Null,
        "Updated plugins live.",
    )
    .await
}

async fn revert_plugin<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let Some(plugin_id) = state::payload_string(payload, "plugin_id") else {
        return Ok(failed("missing plugin_id".to_owned()));
    };
    call_plugin_repos(
        host,
        "revert_plugin",
        json!({ "plugin_id": plugin_id }),
        "Cleared persisted WASM override.",
    )
    .await
}

async fn start_plugin_repo_auth<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let Some(repo_id) = state::payload_string(payload, "repo_id") else {
        return Ok(failed("missing repo_id".to_owned()));
    };
    let method_index = payload
        .get("method_index")
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;
    call_plugin_repos(
        host,
        "start_auth",
        json!({ "repo_id": repo_id, "method_index": method_index }),
        "Repository authentication updated.",
    )
    .await
}

async fn poll_plugin_repo_auth<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let Some(repo_id) = state::payload_string(payload, "repo_id") else {
        return Ok(failed("missing repo_id".to_owned()));
    };
    call_plugin_repos(
        host,
        "poll_auth",
        json!({ "repo_id": repo_id }),
        "Signed in and synced repository.",
    )
    .await
}

async fn cancel_plugin_repo_auth<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let Some(repo_id) = state::payload_string(payload, "repo_id") else {
        return Ok(failed("missing repo_id".to_owned()));
    };
    call_plugin_repos(
        host,
        "cancel_auth",
        json!({ "repo_id": repo_id }),
        "Cancelled repository sign-in.",
    )
    .await
}

async fn sign_out_plugin_repo<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let Some(repo_id) = state::payload_string(payload, "repo_id") else {
        return Ok(failed("missing repo_id".to_owned()));
    };
    call_plugin_repos(
        host,
        "sign_out_repo",
        json!({ "repo_id": repo_id }),
        "Signed out of repository.",
    )
    .await
}

async fn open_repo_auth_url<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let Some(url) = state::payload_string(payload, "url") else {
        return Ok(failed("missing url".to_owned()));
    };
    match host
        .call(services::BROWSER_AUTH, "open_url", json!({ "url": url }))
        .await
    {
        Ok(data) => Ok(done(data)),
        Err(error) => {
            let res = failure(error);
            let msg = res.message.clone();
            let _ = update(host, |studio| studio.status_banner = msg).await;
            Ok(res)
        }
    }
}

async fn set_settings_tab<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let Some(tab) = state::payload_string(payload, "tab") else {
        return Ok(failed("missing tab".to_owned()));
    };
    let normalized = match tab.as_str() {
        "runtimes" => "runtimes",
        "workspaces" => "workspaces",
        "appearance" => "appearance",
        "permissions" => "permissions",
        _ => "models",
    };
    let provider_id = state::payload_string(payload, "provider_id");
    update(host, |studio| {
        studio.settings_tab = normalized.to_owned();
        studio.active_view = "settings".to_owned();
        if let Some(id) = provider_id {
            studio.selected_provider_id = id;
        }
    })
    .await?;
    Ok(done(json!({ "settings_tab": normalized })))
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
    state::emit_updated(host).await?;
    Ok(done(json!({
        "provider_id": provider_id,
        "model": model,
        "pinned": pinned
    })))
}

async fn refresh_models<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let Some(provider_id) = state::payload_string(payload, "provider_id") else {
        return Ok(failed("missing provider_id".to_owned()));
    };
    match host
        .call(
            services::PROVIDERS,
            "refresh_models",
            json!({ "provider_id": provider_id }),
        )
        .await
    {
        Ok(value) => {
            let (label, count) = serde_json::from_value::<
                nacho_contracts::providers::ProviderStateRes,
            >(value)
            .ok()
            .and_then(|state| {
                state
                    .providers
                    .into_iter()
                    .find(|p| p.id == provider_id)
                    .map(|p| (p.label, p.models.len()))
            })
            .unwrap_or_else(|| (provider_id.clone(), 0));
            update(host, |studio| {
                studio.status_banner = Some(format!("Synced {count} models for {label}."));
            })
            .await?;
            Ok(done(json!({ "provider_id": provider_id, "count": count })))
        }
        Err(error) => Ok(failure(error)),
    }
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
    }
}

async fn save_provider<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let Some(provider_id) = provider_id_from_payload(payload) else {
        return Ok(failed("missing provider_id".to_owned()));
    };
    let view = providers::load(host, &provider_id).await;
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
    let view = providers::load(host, &provider_id).await;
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

async fn set_model<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let Some(provider_id) = state::payload_string(payload, "provider_id") else {
        return Ok(failed("missing provider_id".to_owned()));
    };
    let Some(model) = state::payload_string(payload, "model") else {
        return Ok(failed("missing model".to_owned()));
    };
    let request = SelectModelReq {
        provider_id: provider_id.clone(),
        model: model.clone(),
        reasoning_effort: None,
    };
    call_json::<_, _, Value>(host, services::PROVIDERS, "select_model", &request).await?;
    update(host, |studio| studio.selected_provider_id = provider_id).await?;
    Ok(done(json!({ "model": model })))
}

async fn set_reasoning<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let request: SetReasoningReq = serde_json::from_value(payload.clone())
        .map_err(|error| HostError::new("decode", error.to_string()))?;
    call_json::<_, _, Value>(host, services::PROVIDERS, "set_reasoning", &request).await?;
    state::emit_updated(host).await?;
    Ok(done(json!({ "reasoning_effort": request.reasoning_effort })))
}

async fn set_runtime<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let Some(runtime_id) = state::payload_string(payload, "runtime_id") else {
        return Ok(failed("missing runtime_id".to_owned()));
    };
    let studio = state::load(host).await?;
    if let Some(session_id) = studio.selected_session_id.as_deref() {
        let request = SetThreadRuntimeReq {
            session_id: session_id.to_owned(),
            runtime_id: runtime_id.clone(),
        };
        call_json::<_, _, Value>(host, services::RUNTIMES, "set_thread_runtime", &request).await?;
    } else {
        set_default_runtime_id(host, &runtime_id).await?;
    }
    state::emit_updated(host).await?;
    Ok(done(json!({ "runtime_id": runtime_id })))
}

async fn set_default_runtime<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let Some(runtime_id) = state::payload_string(payload, "runtime_id") else {
        return Ok(failed("missing runtime_id".to_owned()));
    };
    set_default_runtime_id(host, &runtime_id).await?;
    state::emit_updated(host).await?;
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
    let Some(project_id) = state::payload_string(payload, "project_id") else {
        return Ok(failed("missing project_id".to_owned()));
    };
    let request = SelectProjectReq {
        project_id: project_id.clone(),
    };
    call_json::<_, _, Value>(host, services::PROJECTS, "select", &request).await?;
    state::emit_updated(host).await?;
    Ok(done(json!({ "project_id": project_id })))
}

async fn add_project<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let Some(path) = field(payload, "workspace_path")
        .or_else(|| state::payload_text(payload, "path"))
    else {
        return Ok(failed("workspace path is required".to_owned()));
    };
    let request = AddProjectReq { path, name: None };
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

fn field(payload: &Value, key: &str) -> Option<String> {
    state::payload_field(payload, key).filter(|value| !value.trim().is_empty())
}

async fn send_prompt<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let prompt = prompt_text(payload).unwrap_or_default();
    let images = prompt_images(payload);
    if prompt.is_empty() && images.is_empty() {
        return Ok(failed("empty prompt".to_owned()));
    }
    run_prompt(host, &prompt, images).await
}

async fn quick_prompt<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let Some(prompt) = state::payload_string(payload, "prompt") else {
        return Ok(failed("missing prompt".to_owned()));
    };
    run_prompt(host, &prompt, Vec::new()).await
}

fn prompt_images(payload: &Value) -> Vec<ImageAttachment> {
    payload
        .get("images")
        .and_then(|value| serde_json::from_value::<Vec<ImageAttachment>>(value.clone()).ok())
        .unwrap_or_default()
}

fn prompt_text(payload: &Value) -> Option<String> {
    let text = field(payload, "prompt")
        .or_else(|| state::payload_string(payload, "text"))
        .or_else(|| state::payload_string(payload, "prompt"))?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

async fn run_prompt<H: Host>(
    host: &H,
    prompt: &str,
    images: Vec<ImageAttachment>,
) -> Result<UiActionRes, HostError> {
    let resolved = providers::resolve(host).await;
    if !resolved.ready {
        return needs_provider(host).await;
    }
    let mut studio = state::load(host).await?;
    if !images.is_empty() && !resolved.supports_vision {
        let model = providers::split_model_display(&resolved.config.model).0;
        let msg = format!(
            "Model {model} does not support image attachments. Switch to a vision-capable model or remove the images."
        );
        return report_prompt_error(host, &mut studio, msg).await;
    }
    let title_seed = if prompt.is_empty() {
        images
            .first()
            .map(|img| format!("Image: {}", img.name))
            .unwrap_or_else(|| "Image".to_owned())
    } else {
        prompt.to_owned()
    };
    let session_id = prepare_session(host, &mut studio, &title_seed).await?;
    let effective_prompt = match maybe_prepare_swarm(host, &mut studio, &session_id, prompt).await {
        Ok(expanded) => expanded,
        Err(message) => return report_prompt_error(host, &mut studio, message).await,
    };
    studio.status_banner = None;
    state::save(host, &studio).await?;
    state::emit_updated(host).await?;
    let request = RunTurnReq {
        session_id,
        prompt: effective_prompt,
        images,
        model_config: resolved.config,
        max_steps: 200,
        step_budget: None,
    };
    let response = dispatch_turn(host, &request).await?;
    if !response.ok {
        studio.status_banner = response.message.clone();
        state::save(host, &studio).await?;
    }
    state::emit_updated(host).await?;
    Ok(response)
}

async fn prepare_session<H: Host>(
    host: &H,
    studio: &mut StudioState,
    prompt: &str,
) -> Result<String, HostError> {
    let created = studio.selected_session_id.is_none();
    let session_id = ensure_session(host, studio, prompt).await?;
    if created {
        bind_project(host, &session_id).await;
        bind_runtime(host, &session_id).await;
    }
    Ok(session_id)
}

async fn report_prompt_error<H: Host>(
    host: &H,
    studio: &mut StudioState,
    message: String,
) -> Result<UiActionRes, HostError> {
    studio.status_banner = Some(message.clone());
    state::save(host, studio).await?;
    state::emit_updated(host).await?;
    Ok(failed(message))
}

async fn maybe_prepare_swarm<H: Host>(
    host: &H,
    studio: &mut StudioState,
    session_id: &str,
    prompt: &str,
) -> Result<String, String> {
    let trimmed = prompt.trim();
    let rest = if trimmed == "/swarm" {
        Some("")
    } else {
        trimmed.strip_prefix("/swarm ")
    };
    let Some(raw_goal) = rest else {
        return Ok(prompt.to_owned());
    };
    let goal = if raw_goal.trim().is_empty() {
        "Swarm session"
    } else {
        raw_goal.trim()
    };
    let title: String = goal.chars().take(60).collect();
    let req = SwarmTitleReq {
        session_id: session_id.to_owned(),
        title,
    };
    if let Err(error) = call_json::<_, _, Value>(host, services::SWARM, "title", &req).await {
        return Err(format!("Swarm unavailable: {}", error.message));
    }
    studio.drawer = "agents".to_owned();
    Ok(format!(
        "Start a multi-agent swarm as @coordinator for this goal:\n{goal}\n\n\
         Break the work into clear roles, spawn workers with swarm_add, coordinate on the \
         shared board using swarm_post with @mentions, inspect progress with swarm_read and \
         swarm_status, and synthesize the final result."
    ))
}

async fn needs_provider<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    update(host, |studio| {
        studio.status_banner = Some("Connect a model provider first to run threads.".to_owned());
        studio.active_view = "settings".to_owned();
    })
    .await?;
    Ok(failed("connect a model provider first".to_owned()))
}

async fn dispatch_turn<H: Host>(host: &H, request: &RunTurnReq) -> Result<UiActionRes, HostError> {
    match call_json::<_, _, TurnRes>(host, services::RUNTIMES, "run_turn", request).await {
        Ok(turn) => Ok(done(encode(&turn)?)),
        Err(error) if runtime::unavailable(&error) => {
            let turn: TurnRes = call_json(host, services::LOOP, "run_turn", request).await?;
            Ok(done(encode(&turn)?))
        }
        Err(error) => Ok(failure(error)),
    }
}

async fn resume<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    let studio = state::load(host).await?;
    let Some(session_id) = studio.selected_session_id.clone() else {
        return Ok(failed("no session selected".to_owned()));
    };
    let request = ResumeReq {
        session_id,
        step_budget: None,
    };
    let response = dispatch_resume(host, &request).await?;
    state::emit_updated(host).await?;
    Ok(response)
}

async fn dispatch_resume<H: Host>(host: &H, request: &ResumeReq) -> Result<UiActionRes, HostError> {
    match call_json::<_, _, TurnRes>(host, services::RUNTIMES, "resume", request).await {
        Ok(turn) => Ok(done(encode(&turn)?)),
        Err(error) if runtime::unavailable(&error) => {
            let turn: TurnRes = call_json(host, services::LOOP, "resume", request).await?;
            Ok(done(encode(&turn)?))
        }
        Err(error) => Ok(failure(error)),
    }
}

async fn stop_turn<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    let studio = state::load(host).await?;
    let Some(session_id) = studio.selected_session_id.clone() else {
        return Ok(failed("no session selected".to_owned()));
    };
    let request = CancelTurnReq { session_id };
    let _ = call_json::<_, _, Value>(host, services::LOOP, "cancel_turn", &request).await;
    state::emit_updated(host).await?;
    Ok(done(Value::Null))
}

async fn fork_session<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let mut studio = state::load(host).await?;
    let Some(source) = studio.selected_session_id.clone() else {
        return Ok(failed("no session selected".to_owned()));
    };
    let sessions = sessions(host).await;
    let title = sessions
        .iter()
        .find(|session| session.id == source)
        .map_or_else(|| "Thread".to_owned(), |session| session.title.clone());
    let up_to_seq = payload.get("up_to_seq").and_then(Value::as_u64);
    let id = hash_id("fork", &format!("{source}:{}:{up_to_seq:?}", sessions.len()));
    let request = ForkSessionReq {
        source_session_id: source,
        new_session_id: id.clone(),
        title: format!("Fork of {title}"),
        up_to_seq,
    };
    let _: SessionMeta = call_json(host, services::SESSION, "fork_session", &request).await?;
    studio.selected_session_id = Some(id.clone());
    studio.active_view = state::CHAT.to_owned();
    state::save(host, &studio).await?;
    state::emit_updated(host).await?;
    Ok(done(json!({ "session_id": id })))
}

async fn open_file<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let Some(path) = state::payload_string(payload, "path") else {
        return Ok(failed("missing path".to_owned()));
    };
    update(host, |studio| {
        studio.selected_file = Some(path.clone());
        studio.drawer = "files".to_owned();
        studio.active_view = state::CHAT.to_owned();
    })
    .await?;
    Ok(done(json!({ "path": path })))
}

async fn toggle_plugin<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let Some(plugin_id) = state::payload_string(payload, "plugin_id") else {
        return Ok(failed("missing plugin_id".to_owned()));
    };
    let checked = payload
        .get("checked")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let method = if checked {
        "enable_plugin"
    } else {
        "disable_plugin"
    };
    let request = PluginToggleReq {
        plugin_id: plugin_id.clone(),
    };
    match call_json::<_, _, Value>(host, services::KERNEL_CONTROL, method, &request).await {
        Ok(_) => {
            let _ = state::emit_updated(host).await;
            Ok(done(json!({ "plugin_id": plugin_id, "checked": checked })))
        }
        Err(error) => {
            let res = failure(error);
            let msg = res.message.clone();
            let _ = update(host, |studio| studio.status_banner = msg).await;
            Ok(res)
        }
    }
}

async fn load_plugin_file<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let Some(path) = field(payload, "plugin_wasm_path")
        .or_else(|| state::payload_text(payload, "path"))
    else {
        return Ok(failed("plugin .wasm path is required".to_owned()));
    };
    let request = PluginLoadFileReq { path };
    match call_json::<_, _, Value>(host, services::KERNEL_CONTROL, "load_plugin_file", &request)
        .await
    {
        Ok(value) => {
            let id = value
                .get("plugin_id")
                .and_then(Value::as_str)
                .unwrap_or("plugin")
                .to_owned();
            let verb = if value.get("reloaded").and_then(Value::as_bool) == Some(true) {
                "Hot-reloaded"
            } else {
                "Loaded"
            };
            let _ = update(host, |studio| {
                studio.status_banner = Some(format!("{verb} {id}."));
            })
            .await;
            Ok(done(value))
        }
        Err(error) => {
            let res = failure(error);
            let msg = res.message.clone();
            let _ = update(host, |studio| studio.status_banner = msg).await;
            Ok(res)
        }
    }
}

async fn unload_plugin<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let Some(plugin_id) = state::payload_string(payload, "plugin_id") else {
        return Ok(failed("missing plugin_id".to_owned()));
    };
    let request = PluginUnloadReq {
        plugin_id: plugin_id.clone(),
    };
    match call_json::<_, _, Value>(host, services::KERNEL_CONTROL, "unload_plugin", &request).await
    {
        Ok(_) => {
            let _ = state::emit_updated(host).await;
            Ok(done(json!({ "plugin_id": plugin_id, "unloaded": true })))
        }
        Err(error) => {
            let res = failure(error);
            let msg = res.message.clone();
            let _ = update(host, |studio| studio.status_banner = msg).await;
            Ok(res)
        }
    }
}

async fn ensure_session<H: Host>(
    host: &H,
    studio: &mut StudioState,
    prompt: &str,
) -> Result<String, HostError> {
    if let Some(id) = studio.selected_session_id.clone() {
        return Ok(id);
    }
    let sessions = sessions(host).await;
    let id = hash_id("thread", &format!("turn:{}:{prompt}", sessions.len()));
    let request = CreateSessionReq {
        id: id.clone(),
        title: title_from(prompt),
    };
    let _: SessionMeta = call_json(host, services::SESSION, "create_session", &request).await?;
    studio.selected_session_id = Some(id.clone());
    Ok(id)
}

fn title_from(prompt: &str) -> String {
    let single: String = prompt.split_whitespace().collect::<Vec<&str>>().join(" ");
    let title: String = single.chars().take(40).collect();
    if title.is_empty() {
        "New Thread".to_owned()
    } else {
        title
    }
}

async fn sessions<H: Host>(host: &H) -> Vec<SessionMeta> {
    call_json::<_, _, ListSessionsRes>(host, services::SESSION, "list_sessions", &Value::Null)
        .await
        .map_or_else(|_| Vec::new(), |response| response.sessions)
}

async fn bind_project<H: Host>(host: &H, session_id: &str) {
    let Some(project) = projects::load(host).await.active else {
        return;
    };
    let request = json!({ "session_id": session_id, "project_id": project.id });
    let _ = call_json::<_, _, Value>(host, services::PROJECTS, "bind_session", &request).await;
}

async fn bind_runtime<H: Host>(host: &H, session_id: &str) {
    let target = runtime::list(host).await.default_runtime_id;
    if target.is_empty() {
        return;
    }
    let request = SetThreadRuntimeReq {
        session_id: session_id.to_owned(),
        runtime_id: target,
    };
    let _ = call_json::<_, _, Value>(host, services::RUNTIMES, "set_thread_runtime", &request).await;
}

async fn update<H: Host, F>(host: &H, change: F) -> Result<(), HostError>
where
    F: FnOnce(&mut StudioState),
{
    let mut studio = state::load(host).await?;
    change(&mut studio);
    state::save(host, &studio).await?;
    state::emit_updated(host).await
}

fn done(data: Value) -> UiActionRes {
    UiActionRes {
        ok: true,
        message: None,
        data,
    }
}

fn failed(message: String) -> UiActionRes {
    UiActionRes {
        ok: false,
        message: Some(message),
        data: Value::Null,
    }
}

fn failure(error: HostError) -> UiActionRes {
    let message = if error.code.is_empty() || error.code == "kernel" {
        error.message
    } else {
        format!("{}: {}", error.code, error.message)
    };
    failed(message)
}

fn unknown(service: &str, method: &str) -> HostError {
    HostError::new(
        "unknown_method",
        format!("unsupported call {service}.{method}"),
    )
}
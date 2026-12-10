use nacho_contracts::providers::{
    SaveProviderReq, SelectModelReq, TestProviderReq, TestProviderRes,
};
use nacho_contracts::runtime::{RuntimeReadiness, SetDefaultRuntimeReq, SetRuntimeEnabledReq};
use nacho_contracts::services;
use nacho_contracts::ui::UiActionRes;
use serde_json::{Value, json};

use crate::api::{emit_updated, failed, ok_res};
use crate::host::{Host, HostError, call_json, call_void};
use crate::model;
use crate::provider_actions;
use crate::state::{self, SheetFeedback};

pub(crate) async fn toggle_expand_agent<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let Some(id) = payload.get("id").and_then(Value::as_str) else {
        return Ok(failed("Missing agent id".to_owned()));
    };
    let mut ui_state = state::load(host).await;
    if ui_state.expanded_agent.as_deref() == Some(id) {
        ui_state.expanded_agent = None;
    } else {
        ui_state.expanded_agent = Some(id.to_owned());
    }
    ui_state.provider_feedback = None;
    state::save(host, &ui_state).await?;
    emit_updated(host).await?;
    Ok(ok_res(None))
}

pub(crate) async fn toggle_expand_api_provider<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let Some(id) = payload.get("provider_id").and_then(Value::as_str) else {
        return Ok(failed("Missing provider_id".to_owned()));
    };
    let mut ui_state = state::load(host).await;
    if ui_state.expanded_api_provider.as_deref() == Some(id) {
        ui_state.expanded_api_provider = None;
    } else {
        ui_state.expanded_api_provider = Some(id.to_owned());
    }
    ui_state.provider_feedback = None;
    state::save(host, &ui_state).await?;
    emit_updated(host).await?;
    Ok(ok_res(None))
}

pub(crate) async fn select_default_agent<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let kind = payload
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("engine");
    let view = model::load(host).await;
    let req = if kind == "harness" {
        let Some(harness_id) = payload.get("harness_id").and_then(Value::as_str) else {
            return Ok(failed("Missing harness_id".to_owned()));
        };
        let Some(acp) = view.acp_preset() else {
            return Ok(failed("Remote agent provider is not active".to_owned()));
        };
        SelectModelReq {
            provider_id: acp.id.clone(),
            model: harness_id.to_owned(),
            reasoning_effort: None,
            account_id: None,
        }
    } else {
        let ready = view.ready_api_providers();
        let Some(first) = ready.first() else {
            return Ok(failed("Connect a model provider first".to_owned()));
        };
        let Some(model_name) = first.models.first() else {
            return Ok(failed("No models available on provider".to_owned()));
        };
        SelectModelReq {
            provider_id: first.id.clone(),
            model: model_name.clone(),
            reasoning_effort: None,
            account_id: None,
        }
    };
    call_void(host, services::PROVIDERS, "select_model", &req).await?;
    emit_updated(host).await?;
    Ok(ok_res(None))
}

pub(crate) async fn select_default_model<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let Some(provider_id) = payload.get("provider_id").and_then(Value::as_str) else {
        return Ok(failed("Missing provider_id".to_owned()));
    };
    let Some(model_name) = payload.get("model").and_then(Value::as_str) else {
        return Ok(failed("Missing model".to_owned()));
    };
    let req = SelectModelReq {
        provider_id: provider_id.to_owned(),
        model: model_name.to_owned(),
        reasoning_effort: None,
        account_id: None,
    };
    call_void(host, services::PROVIDERS, "select_model", &req).await?;
    emit_updated(host).await?;
    Ok(ok_res(None))
}

pub(crate) async fn set_default_runtime<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let Some(runtime_id) = payload.get("runtime_id").and_then(Value::as_str) else {
        return Ok(failed("Missing runtime_id".to_owned()));
    };
    let view = model::load(host).await;
    let target = view
        .runtimes
        .as_ref()
        .and_then(|list| list.runtimes.iter().find(|r| r.id == runtime_id));
    let is_ready = target.is_some_and(|r| r.readiness == RuntimeReadiness::Ready);
    if !is_ready
        && let Some(row) = view.find_row_by_runtime(runtime_id)
    {
        return provider_actions::open_provider(host, &json!({ "key": row.key })).await;
    }
    if target.is_some_and(|r| !r.enabled) {
        let _ = call_void(
            host,
            services::RUNTIMES,
            "set_enabled",
            &SetRuntimeEnabledReq {
                runtime_id: runtime_id.to_owned(),
                enabled: true,
            },
        )
        .await;
    }
    let req = SetDefaultRuntimeReq {
        runtime_id: runtime_id.to_owned(),
    };
    call_void(host, services::RUNTIMES, "set_default", &req).await?;
    emit_updated(host).await?;
    Ok(ok_res(None))
}

pub(crate) async fn save_api_provider<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let Some(provider_id) = resolve_provider_id(payload) else {
        return Ok(failed("Missing provider_id".to_owned()));
    };
    let key_field = format!("agent-api-key-{provider_id}");
    let url_field = format!("agent-api-url-{provider_id}");
    let api_key = extract_named_field(payload, &key_field);
    let base_url = extract_named_field(payload, &url_field);
    let req = SaveProviderReq {
        provider_id: provider_id.clone(),
        model: None,
        api_key,
        base_url,
        account_id: None,
    };
    let result = call_void(host, services::PROVIDERS, "save_provider", &req).await;
    let mut ui_state = state::load(host).await;
    let res = match result {
        Ok(()) => {
            ui_state.provider_feedback = Some(SheetFeedback {
                message: "Saved provider configuration".to_owned(),
                is_error: false,
            });
            ok_res(Some("Saved provider configuration".to_owned()))
        }
        Err(err) => {
            let msg = clean_error(&err.message);
            ui_state.provider_feedback = Some(SheetFeedback {
                message: msg.clone(),
                is_error: true,
            });
            failed(msg)
        }
    };
    state::save(host, &ui_state).await?;
    emit_updated(host).await?;
    Ok(res)
}

pub(crate) async fn test_api_provider<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let Some(provider_id) = payload.get("provider_id").and_then(Value::as_str) else {
        return Ok(failed("Missing provider_id".to_owned()));
    };
    let req = TestProviderReq {
        provider_id: provider_id.to_owned(),
        model: None,
        account_id: None,
    };
    let mut ui_state = state::load(host).await;
    let res = match call_json::<_, _, TestProviderRes>(
        host,
        services::PROVIDERS,
        "test_provider",
        &req,
    )
    .await
    {
        Ok(test) => {
            ui_state.provider_feedback = Some(SheetFeedback {
                message: test.message.clone(),
                is_error: !test.ok,
            });
            if test.ok {
                ok_res(Some(test.message))
            } else {
                failed(test.message)
            }
        }
        Err(err) => {
            let msg = clean_error(&err.message);
            ui_state.provider_feedback = Some(SheetFeedback {
                message: msg.clone(),
                is_error: true,
            });
            failed(msg)
        }
    };
    state::save(host, &ui_state).await?;
    emit_updated(host).await?;
    Ok(res)
}

pub(crate) async fn clear_api_provider<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let Some(provider_id) = payload.get("provider_id").and_then(Value::as_str) else {
        return Ok(failed("Missing provider_id".to_owned()));
    };
    call_void(
        host,
        services::PROVIDERS,
        "clear_key",
        &json!({ "provider_id": provider_id }),
    )
    .await?;
    let mut ui_state = state::load(host).await;
    ui_state.expanded_api_provider = None;
    ui_state.provider_feedback = Some(SheetFeedback {
        message: "Disconnected provider".to_owned(),
        is_error: false,
    });
    state::save(host, &ui_state).await?;
    emit_updated(host).await?;
    Ok(ok_res(Some("Disconnected provider".to_owned())))
}

fn resolve_provider_id(payload: &Value) -> Option<String> {
    if let Some(id) = payload.get("provider_id").and_then(Value::as_str) {
        return Some(id.to_owned());
    }
    let field_id = payload.get("field_id").and_then(Value::as_str)?;
    field_id
        .strip_prefix("agent-api-key-")
        .or_else(|| field_id.strip_prefix("agent-api-url-"))
        .map(str::to_owned)
}

fn extract_named_field(payload: &Value, field_id: &str) -> Option<String> {
    if let Some(val) = payload
        .get("fields")
        .and_then(|f| f.get(field_id))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(val.to_owned());
    }
    if payload.get("field_id").and_then(Value::as_str) == Some(field_id) {
        return payload
            .get("value")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
    }
    None
}

fn clean_error(msg: &str) -> String {
    if let Some(rest) = msg.strip_prefix("plugin error [")
        && let Some((_, tail)) = rest.split_once("]: ")
    {
        return tail.trim().to_owned();
    }
    msg.trim().to_owned()
}

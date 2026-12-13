use nacho_contracts::acp_remote::{
    AcpCheckVersionsReq, AcpHarnessAuthReq, AcpHarnessIntegrations, AcpHarnessVersionStatus,
    AcpUpdatePhase,
};
use nacho_contracts::providers::{SaveProviderReq, TestProviderReq, TestProviderRes};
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
    let expanding = ui_state.expanded_agent.as_deref() != Some(id);
    if expanding {
        ui_state.expanded_agent = Some(id.to_owned());
    } else {
        ui_state.expanded_agent = None;
    }
    ui_state.provider_feedback = None;
    state::save(host, &ui_state).await?;
    emit_updated(host).await?;
    if expanding {
        maybe_probe_multi_provider(host, id).await;
    }
    Ok(ok_res(None))
}

async fn maybe_probe_multi_provider<H: Host>(host: &H, harness_id: &str) {
    let view = model::load(host).await;
    if !view.active_host_ready() || view.integrations_for(harness_id).is_some() {
        return;
    }
    let is_multi = view
        .acp
        .as_ref()
        .and_then(|acp| acp.harnesses.iter().find(|h| h.id == harness_id))
        .is_some_and(model::is_multi_provider_harness);
    if !is_multi {
        return;
    }
    let mut ui_state = state::load(host).await;
    ui_state.set_loading_integrations(Some(harness_id.to_owned()));
    let _ = state::save(host, &ui_state).await;
    let _ = emit_updated(host).await;
    let _ = call_json::<_, _, AcpHarnessIntegrations>(
        host,
        services::ACP_REMOTE,
        "list_integrations",
        &AcpHarnessAuthReq {
            harness_id: harness_id.to_owned(),
        },
    )
    .await;
    let mut ui_state = state::load(host).await;
    if ui_state.loading_integrations.as_deref() == Some(harness_id) {
        ui_state.set_loading_integrations(None);
        let _ = state::save(host, &ui_state).await;
    }
    let _ = emit_updated(host).await;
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
        Err(_) => {
            let msg = "Request failed. Check the configuration and try again.".to_owned();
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
    let res =
        match call_json::<_, _, TestProviderRes>(host, services::PROVIDERS, "test_provider", &req)
            .await
        {
            Ok(mut test) => {
                test.message = if test.ok {
                    "Provider responded".to_owned()
                } else {
                    "Provider test failed. Check the URL and credentials.".to_owned()
                };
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
            Err(_) => {
                let msg = "Request failed. Check the configuration and try again.".to_owned();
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

pub(crate) async fn check_cli_updates<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    let req = AcpCheckVersionsReq {
        force: true,
        harness_id: None,
    };
    let mut ui_state = state::load(host).await;
    let res = match call_json::<_, _, Vec<AcpHarnessVersionStatus>>(
        host,
        services::ACP_REMOTE,
        "check_versions",
        &req,
    )
    .await
    {
        Ok(statuses) => {
            let outdated = statuses.iter().filter(|s| s.update_available).count();
            let msg = match outdated {
                0 => "All installed CLIs are up to date".to_owned(),
                1 => "1 CLI update available".to_owned(),
                n => format!("{n} CLI updates available"),
            };
            ui_state.banner = Some(msg.clone());
            ok_res(Some(msg))
        }
        Err(_) => {
            let msg = "Request failed. Check the configuration and try again.".to_owned();
            ui_state.banner = Some(msg.clone());
            failed(msg)
        }
    };
    state::save(host, &ui_state).await?;
    emit_updated(host).await?;
    Ok(res)
}

pub(crate) async fn update_cli_harness<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let Some(harness_id) = payload.get("harness_id").and_then(Value::as_str) else {
        return Ok(failed("Missing harness_id".to_owned()));
    };
    let req = AcpHarnessAuthReq {
        harness_id: harness_id.to_owned(),
    };
    let mut ui_state = state::load(host).await;
    let res = match call_json::<_, _, AcpHarnessVersionStatus>(
        host,
        services::ACP_REMOTE,
        "update_harness",
        &req,
    )
    .await
    {
        Ok(status) => {
            if status.phase == AcpUpdatePhase::Failed {
                let err_msg = "CLI update failed".to_owned();
                ui_state.banner = Some(err_msg.clone());
                failed(err_msg)
            } else {
                ui_state.banner = None;
                ok_res(None)
            }
        }
        Err(_) => {
            let msg = "Request failed. Check the configuration and try again.".to_owned();
            ui_state.banner = Some(msg.clone());
            failed(msg)
        }
    };
    state::save(host, &ui_state).await?;
    emit_updated(host).await?;
    Ok(res)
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

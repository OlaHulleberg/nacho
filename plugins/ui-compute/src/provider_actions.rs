use nacho_contracts::acp_remote::SetAcpHostEnabledReq;
use nacho_contracts::runtime::SetRuntimeEnabledReq;
use nacho_contracts::sandbox::{
    SandboxCliAuthState, SandboxConnectProbeRes, SetSandboxBudgetReq,
};
use nacho_contracts::services;
use nacho_contracts::ui::{UiActionReq, UiActionRes};
use serde_json::{Map, Value, json};

use crate::api::{emit_updated, failed, ok_res};
use crate::auth_actions;
use crate::host::{Host, HostError, call_json, call_void, decode, encode};
use crate::model::{self, ComputeRow};
use crate::state::{self, ActiveSheet, SheetFeedback};

pub(crate) async fn toggle_compute_enabled<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let Some(key) = payload.get("key").and_then(Value::as_str) else {
        return Ok(failed("Missing provider key".to_owned()));
    };
    let enabled = payload
        .get("checked")
        .or_else(|| payload.get("enabled"))
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let view = model::load(host).await;
    let Some(row) = view.find_row(key) else {
        return Ok(failed("Compute host not found".to_owned()));
    };
    if let Some(sb) = &row.sandbox {
        let mut budget = sb.budget.clone();
        budget.enabled = enabled;
        let _ = call_void(
            host,
            services::SANDBOXES,
            "set_budget",
            &SetSandboxBudgetReq {
                provider_id: sb.provider.id.clone(),
                budget,
            },
        )
        .await;
    }
    if let Some(rt) = &row.runtime {
        let _ = call_void(
            host,
            services::RUNTIMES,
            "set_enabled",
            &SetRuntimeEnabledReq {
                runtime_id: rt.id.clone(),
                enabled,
            },
        )
        .await;
    }
    if let Some(acp_host) = &row.acp_host {
        let _ = call_void(
            host,
            services::ACP_REMOTE,
            "set_host_enabled",
            &SetAcpHostEnabledReq {
                host_id: acp_host.id.clone(),
                enabled,
            },
        )
        .await;
    }
    emit_updated(host).await?;
    Ok(ok_res(None))
}

pub(crate) async fn open_provider<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let Some(key) = payload.get("key").and_then(Value::as_str) else {
        return Ok(failed("Missing provider key".to_owned()));
    };
    let view = model::load(host).await;
    let probe = probe_for_row(host, view.find_row(key)).await;
    let mut ui_state = state::load(host).await;
    auth_actions::cancel_pending_if_any(host, &ui_state).await;
    ui_state.replace_sheet(Some(ActiveSheet::Provider {
        key: key.to_owned(),
        connect_probe: probe,
        feedback: None,
        confirming_disconnect: false,
    }));
    state::save(host, &ui_state).await?;
    emit_updated(host).await?;
    Ok(ok_res(None))
}

pub(crate) async fn recheck_provider_connect<H: Host>(
    host: &H,
) -> Result<UiActionRes, HostError> {
    let mut ui_state = state::load(host).await;
    let Some(key) = active_provider_key(&ui_state) else {
        return Ok(failed("No provider sheet is open".to_owned()));
    };
    let view = model::load_fresh(host).await;
    let probe = probe_for_row(host, view.find_row(&key)).await;
    let feedback = probe.as_ref().map(probe_recheck_feedback);
    ui_state.active_sheet = Some(ActiveSheet::Provider {
        key,
        connect_probe: probe,
        feedback: feedback.clone(),
        confirming_disconnect: false,
    });
    state::save(host, &ui_state).await?;
    emit_updated(host).await?;
    Ok(ok_res(feedback.map(|f| f.message)))
}

pub(crate) async fn set_runtime_disconnect_confirm<H: Host>(
    host: &H,
    confirming: bool,
) -> Result<UiActionRes, HostError> {
    let mut ui_state = state::load(host).await;
    if let Some(ActiveSheet::Provider {
        confirming_disconnect,
        ..
    }) = &mut ui_state.active_sheet
    {
        *confirming_disconnect = confirming;
        state::save(host, &ui_state).await?;
        emit_updated(host).await?;
    }
    Ok(ok_res(None))
}

pub(crate) async fn run_provider_action<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let Some(service) = payload.get("service").and_then(Value::as_str) else {
        return Ok(failed("Missing target service".to_owned()));
    };
    let Some(plugin_id) = payload.get("plugin_id").and_then(Value::as_str) else {
        return Ok(failed("Missing target plugin_id".to_owned()));
    };
    let Some(action_id) = payload.get("action_id").and_then(Value::as_str) else {
        return Ok(failed("Missing target action_id".to_owned()));
    };
    let forwarded_payload = merge_target_payload(payload);
    dispatch_to_provider(host, service, plugin_id, action_id, forwarded_payload).await
}

pub(crate) async fn submit_provider_field<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let ui_state = state::load(host).await;
    let Some(key) = active_provider_key(&ui_state) else {
        return Ok(failed("No provider sheet is open".to_owned()));
    };
    let field_id = payload
        .get("field_id")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let value = payload
        .get("value")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let view = model::load(host).await;
    let Some(row) = view.find_row(&key) else {
        return Ok(failed("Provider is no longer available".to_owned()));
    };
    let Some((service, plugin_id, action_id, field_key)) = resolve_field_target(row, field_id) else {
        return Ok(failed("Unknown configuration field".to_owned()));
    };
    let mut fields = Map::new();
    fields.insert(field_id.to_owned(), Value::String(value.to_owned()));
    let body = json!({
        "field": field_key,
        "value": value,
        "fields": Value::Object(fields),
    });
    dispatch_to_provider(host, &service, &plugin_id, &action_id, body).await
}

async fn dispatch_to_provider<H: Host>(
    host: &H,
    service: &str,
    plugin_id: &str,
    action_id: &str,
    body: Value,
) -> Result<UiActionRes, HostError> {
    let before = state::load(host).await;
    let field = body
        .get("fields")
        .and_then(Value::as_object)
        .and_then(|f| f.keys().next())
        .cloned();
    let req = UiActionReq {
        surface_id: "compute-active-sheet".to_owned(),
        plugin_id: plugin_id.to_owned(),
        service: service.to_owned(),
        action_id: action_id.to_owned(),
        payload: body,
    };
    let mut res = match host.call(service, "ui_action", encode(&req)?).await {
        Ok(val) => decode::<UiActionRes>(val)
            .unwrap_or_else(|_| failed("Invalid provider response".to_owned())),
        Err(err) => failed(err.message),
    };
    if field.is_some() && res.ok {
        res.message = None;
    }
    if !res.ok && res.message.as_deref() != Some("Invalid API key") {
        res.message = Some("Could not apply the change. Check the host settings.".to_owned());
    }
    update_sheet_after_action(host, &res, field, before.sheet_revision).await?;
    res.message = None;
    Ok(res)
}

async fn update_sheet_after_action<H: Host>(
    host: &H,
    res: &UiActionRes,
    field: Option<String>,
    revision: u64,
) -> Result<(), HostError> {
    let view = model::load(host).await;
    let mut ui_state = state::load(host).await;
    if revision != ui_state.sheet_revision {
        return Ok(());
    }
    ui_state.saved_field = if res.ok { field } else { None };
    if let Some(ActiveSheet::Provider { key, .. }) = &ui_state.active_sheet
        && let Some(active) = view.find_row(key).and_then(|r| r.acp_host.as_ref())
        && ui_state.saved_field.is_some()
    {
        ui_state.record_contact(active, crate::connection::Contact::Saved);
    }
    if let Some(ActiveSheet::Provider {
        key,
        connect_probe,
        feedback,
        confirming_disconnect,
    }) = &mut ui_state.active_sheet
    {
        *confirming_disconnect = false;
        let row = view.find_row(key);
        let now_connected = row.is_some_and(|r| r.connected);
        if now_connected {
            *connect_probe = None;
        } else if res.ok {
            *connect_probe = probe_for_row(host, row).await;
        }
        *feedback = res.message.clone().map(|message| SheetFeedback {
            message,
            is_error: !res.ok,
        });
    }
    state::save(host, &ui_state).await?;
    emit_updated(host).await?;
    Ok(())
}

async fn probe_for_row<H: Host>(
    host: &H,
    row: Option<&ComputeRow>,
) -> Option<SandboxConnectProbeRes> {
    let row = row?;
    if row.connected {
        return None;
    }
    let sb = row.sandbox.as_ref()?;
    call_json::<_, _, SandboxConnectProbeRes>(
        host,
        &sb.provider.service,
        "probe_connect",
        &Value::Null,
    )
    .await
    .ok()
}

fn probe_recheck_feedback(probe: &SandboxConnectProbeRes) -> SheetFeedback {
    match probe.cli_state {
        SandboxCliAuthState::Authenticated => SheetFeedback {
            message: probe
                .detail
                .clone()
                .unwrap_or_else(|| "Authenticated CLI detected.".to_owned()),
            is_error: false,
        },
        SandboxCliAuthState::NotAuthenticated => SheetFeedback {
            message: probe
                .detail
                .clone()
                .unwrap_or_else(|| "CLI found, not signed in yet.".to_owned()),
            is_error: false,
        },
        SandboxCliAuthState::NotInstalled => SheetFeedback {
            message: "CLI still not detected. Install it first, then click Re-check.".to_owned(),
            is_error: true,
        },
        SandboxCliAuthState::Unavailable => SheetFeedback {
            message: "CLI auto-detection is unavailable here; enter an API key below.".to_owned(),
            is_error: false,
        },
    }
}

fn merge_target_payload(payload: &Value) -> Value {
    let mut out = match payload.get("payload") {
        Some(Value::Object(map)) => map.clone(),
        _ => Map::new(),
    };
    if let Some(fields) = payload.get("fields") {
        out.insert("fields".to_owned(), fields.clone());
    }
    Value::Object(out)
}

fn resolve_field_target(
    row: &ComputeRow,
    field_id: &str,
) -> Option<(String, String, String, String)> {
    if let Some(sb) = &row.sandbox {
        for field in &sb.provider.config_fields {
            let expected = format!("compute-sb-field-{}-{}", sb.provider.id, field.key);
            if expected == field_id {
                return Some((
                    sb.provider.service.clone(),
                    sb.provider.plugin_id.clone(),
                    field.action.clone(),
                    field.key.clone(),
                ));
            }
        }
    }
    if let Some(host) = &row.acp_host {
        for field in &host.config_fields {
            let expected = format!("compute-host-field-{}-{}", host.id, field.key);
            if expected == field_id {
                return Some((
                    host.service.clone(),
                    host.plugin_id.clone(),
                    field.action.clone(),
                    field.key.clone(),
                ));
            }
        }
    }
    None
}

fn active_provider_key(ui_state: &state::ComputeUiState) -> Option<String> {
    match &ui_state.active_sheet {
        Some(ActiveSheet::Provider { key, .. }) => Some(key.clone()),
        _ => None,
    }
}

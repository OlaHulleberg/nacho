use std::collections::BTreeMap;

use nacho_contracts::acp_remote::{
    AcpAuthAttempt, AcpConnectIntegrationKeyReq, AcpDisconnectIntegrationReq, AcpHarnessAuthReq,
    AcpHarnessIntegrations, AcpStartIntegrationOAuthReq,
};
use nacho_contracts::services;
use nacho_contracts::ui::UiActionRes;
use serde_json::Value;

use crate::api::{emit_updated, failed, ok_res};
use crate::auth_actions;
use crate::host::{Host, HostError, call_json};
use crate::state::{self, ActiveSheet};

pub(crate) async fn install_harness<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let Some(harness_id) = payload.get("harness_id").and_then(Value::as_str) else {
        return Ok(failed("Missing harness_id".to_owned()));
    };
    let mut ui_state = state::load(host).await;
    ui_state.set_installing(Some(harness_id.to_owned()));
    ui_state.banner = Some("Installing agent runtime on host...".to_owned());
    state::save(host, &ui_state).await?;
    emit_updated(host).await?;
    let outcome = call_json::<_, _, AcpHarnessIntegrations>(
        host,
        services::ACP_REMOTE,
        "install_harness",
        &AcpHarnessAuthReq {
            harness_id: harness_id.to_owned(),
        },
    )
    .await;
    let mut ui_state = state::load(host).await;
    ui_state.set_installing(None);
    let res = match outcome {
        Ok(_) => {
            ui_state.expanded_agent = Some(harness_id.to_owned());
            let msg = "Installation request completed".to_owned();
            ui_state.banner = Some(msg.clone());
            ok_res(Some(msg))
        }
        Err(_) => {
            let msg = "Could not update providers. Check the active host and try again.".to_owned();
            ui_state.banner = Some(msg.clone());
            failed(msg)
        }
    };
    state::save(host, &ui_state).await?;
    emit_updated(host).await?;
    Ok(res)
}

pub(crate) async fn refresh_integrations<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let Some(harness_id) = payload.get("harness_id").and_then(Value::as_str) else {
        return Ok(failed("Missing harness_id".to_owned()));
    };
    let mut ui_state = state::load(host).await;
    ui_state.set_loading_integrations(Some(harness_id.to_owned()));
    state::save(host, &ui_state).await?;
    emit_updated(host).await?;
    let outcome = call_json::<_, _, AcpHarnessIntegrations>(
        host,
        services::ACP_REMOTE,
        "list_integrations",
        &AcpHarnessAuthReq {
            harness_id: harness_id.to_owned(),
        },
    )
    .await;
    let mut ui_state = state::load(host).await;
    ui_state.set_loading_integrations(None);
    let res = match outcome {
        Ok(_) => {
            let msg = "Providers refreshed".to_owned();
            ui_state.banner = Some(msg.clone());
            ok_res(Some(msg))
        }
        Err(_) => {
            let msg = "Could not update providers. Check the active host and try again.".to_owned();
            ui_state.banner = Some(msg.clone());
            failed(msg)
        }
    };
    state::save(host, &ui_state).await?;
    emit_updated(host).await?;
    Ok(res)
}

pub(crate) async fn open_integration_connect<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let Some(harness_id) = payload.get("harness_id").and_then(Value::as_str) else {
        return Ok(failed("Missing harness_id".to_owned()));
    };
    let Some(integration_id) = payload.get("integration_id").and_then(Value::as_str) else {
        return Ok(failed("Missing integration_id".to_owned()));
    };
    let mut ui_state = state::load(host).await;
    auth_actions::cancel_pending_if_any(host, &ui_state).await;
    ui_state.replace_sheet(Some(ActiveSheet::IntegrationConnect {
        harness_id: harness_id.to_owned(),
        integration_id: integration_id.to_owned(),
        starting: false,
        attempt: None,
        error: None,
    }));
    state::save(host, &ui_state).await?;
    emit_updated(host).await?;
    Ok(ok_res(None))
}

pub(crate) async fn start_integration_oauth<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let Some(harness_id) = payload.get("harness_id").and_then(Value::as_str) else {
        return Ok(failed("Missing harness_id".to_owned()));
    };
    let Some(integration_id) = payload.get("integration_id").and_then(Value::as_str) else {
        return Ok(failed("Missing integration_id".to_owned()));
    };
    let Some(method_id) = payload.get("method_id").and_then(Value::as_str) else {
        return Ok(failed("Missing method_id".to_owned()));
    };
    let answers = collect_form_answers(payload, harness_id, integration_id, method_id);
    let mut ui_state = state::load(host).await;
    if resolve_sheet_ids(payload, &ui_state).is_none() {
        return Ok(ok_res(None));
    }
    if let Some(ActiveSheet::IntegrationConnect {
        starting, error, ..
    }) = &mut ui_state.active_sheet
    {
        *starting = true;
        *error = None;
    }
    ui_state.sheet_revision = ui_state.sheet_revision.wrapping_add(1);
    state::save(host, &ui_state).await?;
    emit_updated(host).await?;
    let outcome = call_json::<_, _, AcpAuthAttempt>(
        host,
        services::ACP_REMOTE,
        "start_integration_oauth",
        &AcpStartIntegrationOAuthReq {
            harness_id: harness_id.to_owned(),
            integration_id: integration_id.to_owned(),
            method_id: method_id.to_owned(),
            answers,
        },
    )
    .await;
    auth_actions::finish_attempt(host, &ui_state, outcome).await
}

pub(crate) async fn connect_integration_key<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let ui_state = state::load(host).await;
    let (harness_id, integration_id) = match resolve_sheet_ids(payload, &ui_state) {
        Some(pair) => pair,
        None => return Ok(failed("Missing integration context".to_owned())),
    };
    let key_field = format!("compute-int-key-{harness_id}-{integration_id}");
    let Some(key) = extract_field(payload, &key_field) else {
        return Ok(failed("Enter an API key".to_owned()));
    };
    let answers = collect_form_answers(payload, &harness_id, &integration_id, "key");
    let outcome = call_json::<_, _, AcpHarnessIntegrations>(
        host,
        services::ACP_REMOTE,
        "connect_integration_key",
        &AcpConnectIntegrationKeyReq {
            harness_id: harness_id.clone(),
            integration_id: integration_id.clone(),
            key,
            answers,
        },
    )
    .await;
    let connected = outcome.map(|info| {
        info.integrations
            .iter()
            .any(|p| p.id == integration_id && !p.connections.is_empty())
    });
    auth_actions::finish_key(host, &ui_state, connected).await
}

pub(crate) async fn disconnect_integration<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let Some(harness_id) = payload.get("harness_id").and_then(Value::as_str) else {
        return Ok(failed("Missing harness_id".to_owned()));
    };
    let Some(credential_id) = payload.get("credential_id").and_then(Value::as_str) else {
        return Ok(failed("Missing credential_id".to_owned()));
    };
    let outcome = call_json::<_, _, AcpHarnessIntegrations>(
        host,
        services::ACP_REMOTE,
        "disconnect_integration",
        &AcpDisconnectIntegrationReq {
            harness_id: harness_id.to_owned(),
            credential_id: credential_id.to_owned(),
        },
    )
    .await;
    match outcome {
        Ok(_) => {
            let mut ui_state = state::load(host).await;
            let msg = "Provider settings updated".to_owned();
            ui_state.banner = Some(msg.clone());
            state::save(host, &ui_state).await?;
            emit_updated(host).await?;
            Ok(ok_res(Some(msg)))
        }
        Err(_) => Ok(failed(
            "Could not disconnect provider. Check the active host.".to_owned(),
        )),
    }
}

pub(crate) async fn reset_integration_attempt<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    let mut ui_state = state::load(host).await;
    let old = ui_state.clone();
    ui_state.sheet_revision = ui_state.sheet_revision.wrapping_add(1);
    if let Some(ActiveSheet::IntegrationConnect {
        attempt,
        error,
        starting,
        ..
    }) = &mut ui_state.active_sheet
    {
        *starting = false;
        *attempt = None;
        *error = None;
    }
    state::save(host, &ui_state).await?;
    emit_updated(host).await?;
    auth_actions::cancel_pending_if_any(host, &old).await;
    Ok(ok_res(None))
}

fn resolve_sheet_ids(
    payload: &Value,
    ui_state: &state::ComputeUiState,
) -> Option<(String, String)> {
    let Some(ActiveSheet::IntegrationConnect {
        harness_id,
        integration_id,
        starting: false,
        attempt: None,
        ..
    }) = &ui_state.active_sheet
    else {
        return None;
    };
    if payload
        .get("harness_id")
        .and_then(Value::as_str)
        .is_some_and(|id| id != harness_id)
        || payload
            .get("integration_id")
            .and_then(Value::as_str)
            .is_some_and(|id| id != integration_id)
    {
        return None;
    }
    Some((harness_id.clone(), integration_id.clone()))
}

fn extract_field(payload: &Value, field_id: &str) -> Option<String> {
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
    payload
        .get("key")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn collect_form_answers(
    payload: &Value,
    harness_id: &str,
    integration_id: &str,
    method_id: &str,
) -> BTreeMap<String, String> {
    let mut answers = BTreeMap::new();
    let prefix = format!("compute-int-form-{harness_id}-{integration_id}-{method_id}-");
    if let Some(fields) = payload.get("fields").and_then(Value::as_object) {
        for (k, v) in fields {
            if let Some(form_key) = k.strip_prefix(&prefix)
                && let Some(val) = v.as_str().map(str::trim).filter(|s| !s.is_empty())
            {
                answers.insert(form_key.to_owned(), val.to_owned());
            }
        }
    }
    if let Some(explicit) = payload.get("answers").and_then(Value::as_object) {
        for (k, v) in explicit {
            if let Some(val) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                answers.insert(k.clone(), val.to_owned());
            }
        }
    }
    answers
}

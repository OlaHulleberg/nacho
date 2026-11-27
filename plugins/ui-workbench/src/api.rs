use nacho_contracts::protocol::PluginUnloadReq;
use nacho_contracts::services;
use nacho_contracts::ui::{RegisterUiProviderReq, UiActionReq, UiActionRes, UiSlot};
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_json, call_void, decode, encode};
use crate::manifest::{ID, SERVICE};
use crate::render;
use crate::state;

pub(crate) const PRIORITY: i32 = 100;

pub(crate) async fn mount<H: Host>(host: &H) -> Result<(), HostError> {
    let request = RegisterUiProviderReq {
        id: "nacho.ui.workbench.right-drawer".to_owned(),
        plugin_id: ID.to_owned(),
        service: SERVICE.to_owned(),
        slot: UiSlot::Named {
            name: "right_drawer".to_owned(),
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
        "select_file" => select_file(host, &request.payload).await?,
        "toggle_plugin" => toggle_plugin(host, &request.payload).await?,
        "refresh_marketplace" => refresh(host).await?,
        other => failed(format!("unsupported action {other}")),
    };
    encode(&response)
}

async fn select_file<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let Some(path) = state::payload_string(payload, "path") else {
        return Ok(failed("missing path".to_owned()));
    };
    let mut studio = state::load(host).await?;
    studio.selected_file = Some(path.clone());
    state::save(host, &studio).await?;
    state::emit_updated(host).await?;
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
    if checked {
        return Ok(done(json!({ "plugin_id": plugin_id })));
    }
    let request = PluginUnloadReq {
        plugin_id: plugin_id.clone(),
    };
    let _: Value = call_json(host, services::KERNEL_CONTROL, "unload_plugin", &request).await?;
    state::emit_updated(host).await?;
    Ok(done(json!({ "plugin_id": plugin_id, "checked": false })))
}

async fn refresh<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    state::emit_updated(host).await?;
    Ok(done(Value::Null))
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

fn unknown(service: &str, method: &str) -> HostError {
    HostError::new(
        "unknown_method",
        format!("unsupported call {service}.{method}"),
    )
}

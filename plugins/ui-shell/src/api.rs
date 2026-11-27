use nacho_contracts::services;
use nacho_contracts::ui::{RegisterUiProviderReq, UiActionReq, UiActionRes, UiSlot};
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_void, decode, encode};
use crate::manifest::{ID, SERVICE};
use crate::render;
use crate::state::{self, CLOSED};

pub(crate) const PRIORITY: i32 = 100;

pub(crate) async fn mount<H: Host>(host: &H) -> Result<(), HostError> {
    let request = RegisterUiProviderReq {
        id: "nacho.ui.shell.window-root".to_owned(),
        plugin_id: ID.to_owned(),
        service: SERVICE.to_owned(),
        slot: UiSlot::WindowRoot,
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
        "toggle_sidebar" => toggle_sidebar(host).await?,
        "toggle_drawer" => toggle_drawer(host, &request.payload).await?,
        "close_drawer" => close_drawer(host).await?,
        other => failed(format!("unsupported action {other}")),
    };
    encode(&response)
}

async fn toggle_sidebar<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    let mut studio = state::load(host).await?;
    studio.sidebar_open = !studio.sidebar_open;
    state::save(host, &studio).await?;
    state::emit_updated(host).await?;
    Ok(done(json!({ "sidebar_open": studio.sidebar_open })))
}

async fn toggle_drawer<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let Some(target) = state::payload_string(payload, "drawer") else {
        return Ok(failed("missing drawer".to_owned()));
    };
    let mut studio = state::load(host).await?;
    studio.drawer = if studio.drawer == target {
        CLOSED.to_owned()
    } else {
        target
    };
    state::save(host, &studio).await?;
    state::emit_updated(host).await?;
    Ok(done(json!({ "drawer": studio.drawer })))
}

async fn close_drawer<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    let mut studio = state::load(host).await?;
    studio.drawer = CLOSED.to_owned();
    state::save(host, &studio).await?;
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

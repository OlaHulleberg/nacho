use nacho_contracts::services;
use nacho_contracts::session::{CreateSessionReq, ListSessionsRes, SessionMeta};
use nacho_contracts::ui::{RegisterUiProviderReq, UiActionReq, UiActionRes, UiSlot};
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_json, call_void, decode, encode};
use crate::manifest::{ID, SERVICE};
use crate::nodes::hash_id;
use crate::render;
use crate::state;

pub(crate) const PRIORITY: i32 = 100;

pub(crate) async fn mount<H: Host>(host: &H) -> Result<(), HostError> {
    let request = RegisterUiProviderReq {
        id: "nacho.ui.sidebar.left-rail".to_owned(),
        plugin_id: ID.to_owned(),
        service: SERVICE.to_owned(),
        slot: UiSlot::Named {
            name: "left_rail".to_owned(),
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
        "new_session" => new_session(host).await?,
        "select_session" => select_session(host, &request.payload).await?,
        "set_search" => set_search(host, &request.payload).await?,
        other => failed(format!("unsupported action {other}")),
    };
    encode(&response)
}

async fn new_session<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    let sessions: ListSessionsRes =
        call_json(host, services::SESSION, "list_sessions", &Value::Null).await?;
    let id = hash_id("sess", &format!("new-session:{}", sessions.sessions.len()));
    let request = CreateSessionReq {
        id: id.clone(),
        title: "New Session".to_owned(),
    };
    let _: SessionMeta = call_json(host, services::SESSION, "create_session", &request).await?;
    let mut studio = state::load(host).await?;
    studio.selected_session_id = Some(id.clone());
    state::save(host, &studio).await?;
    state::emit_updated(host).await?;
    Ok(done(json!({ "session_id": id })))
}

async fn select_session<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let Some(id) = state::payload_string(payload, "session_id") else {
        return Ok(failed("missing session_id".to_owned()));
    };
    let mut studio = state::load(host).await?;
    studio.selected_session_id = Some(id.clone());
    state::save(host, &studio).await?;
    state::emit_updated(host).await?;
    Ok(done(json!({ "session_id": id })))
}

async fn set_search<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let text = state::payload_string(payload, "text").unwrap_or_default();
    let mut studio = state::load(host).await?;
    studio.search_query = text.clone();
    state::save(host, &studio).await?;
    state::emit_updated(host).await?;
    Ok(done(json!({ "search_query": text })))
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

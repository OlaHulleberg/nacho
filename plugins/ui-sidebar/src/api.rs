mod archive;
mod pins;
mod search;
mod titles;

use nacho_contracts::services;
use nacho_contracts::session::{DeleteSessionReq, SetArchivedReq};
use nacho_contracts::ui::{
    KeybindingScope, RegisterKeybindingsReq, UiActionReq, UiActionRes, UiClientContext,
    UiClientRequest, UiKeybinding,
};
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_json, call_void, decode, encode};
use crate::manifest::{ID, SERVICE};
use crate::render;
use crate::state;

pub(crate) const PRIORITY: i32 = 100;

pub(crate) async fn mount<H: Host>(host: &H) -> Result<(), HostError> {
    let request = json!({
        "id": "nacho.ui.sidebar.left-rail",
        "plugin_id": ID,
        "service": SERVICE,
        "slot": "left_rail",
        "priority": PRIORITY,
        "scoped_invalidation": true
    });
    let _ = call_void(host, "service.ui.shell", "register_slot_provider", &request).await;
    let ui = state::load_sidebar_ui(host).await;
    if let Some(undo) = ui.undo {
        let _ = archive::schedule_expiry(host, undo.expires_at_ms).await;
    }
    bindings(host, ui.search_open).await;
    Ok(())
}

async fn bindings<H: Host>(host: &H, searching: bool) {
    let binding = |name: &str, chord: &str, action: &str| UiKeybinding {
        id: format!("{ID}.{name}"),
        plugin_id: ID.into(),
        chord: chord.into(),
        scope: KeybindingScope::Global,
        service: SERVICE.into(),
        action_id: action.into(),
        payload: Value::Null,
        priority: 0,
    };
    let mut bindings = vec![
        binding("search", "cmd+k", "open_search"),
        binding("new-thread", "cmd+n", "new_thread"),
    ];
    if searching {
        bindings.extend([
            binding("next", "down", "search_next"),
            binding("previous", "up", "search_previous"),
        ]);
    }
    let request = RegisterKeybindingsReq {
        plugin_id: ID.into(),
        bindings,
    };
    let _ = call_void(host, services::UI, "register_keybindings", &request).await;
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
        "render_ui" => encode(&render::surface(host, input).await?),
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
        "new_thread" => new_thread(host, &request.payload).await?,
        "set_zone_filter" | "open_search" | "close_modal" | "rename_thread" | "save_title" | "pick_thread" => {
            navigation(host, &request).await?
        }
        "archive_session" | "unarchive_session" | "undo_archive" => {
            archive::change(host, &request).await?
        }
        "pin_thread" | "unpin_thread" | "reorder_pinned_thread" => {
            pins::change(host, &request).await?
        }
        "reorder_thread" => pins::reorder_thread(host, &request.payload).await?,
        "regenerate_title" => titles::regenerate(host, &request.payload).await,
        "toggle_archived" => toggle_archived(host).await?,
        "delete_session" => delete_session(host, &request.payload).await?,
        "search_submit" | "search_next" | "search_previous" | "search_page" => {
            search::navigate(
                host,
                &request,
                render::uses_drawer(action.client_context.as_ref()),
            )
            .await?
        }
        "set_search" | "clear_search" => search::update(host, &request).await?,
        "request_sign_out" => request_sign_out(host, &request.payload).await?,
        "cancel_sign_out" => cancel_sign_out(host).await?,
        "confirm_sign_out" => confirm_sign_out(host, action.client_context).await?,
        other => failed(format!("unsupported action {other}")),
    };
    encode(&response)
}

async fn navigation<H: Host>(host: &H, req: &UiActionReq) -> Result<UiActionRes, HostError> {
    if req.action_id == "set_zone_filter" {
        return set_zone_filter(host, &req.payload).await;
    }
    let mut ui = state::load_sidebar_ui(host).await;
    let mut studio = state::load(host).await?;
    let was_open = ui.search_open;
    let id = state::payload_string(&req.payload, "session_id");
    match req.action_id.as_str() {
        "open_search" => {
            ui.search_cursor = 0;
            ui.search_open = true;
            ui.rename = None;
            ui.sign_out_confirm = None;
            studio.preferences.remove("focus");
            studio.active_view = state::CHAT.into();
        }
        "rename_thread" => {
            ui.rename = id;
            ui.search_open = false;
            ui.sign_out_confirm = None;
        }
        "save_title" => {
            let Some(id) = ui.rename.take() else {
                return Ok(failed("No thread selected".into()));
            };
            let field = ui.title_field(&id);
            if let Err(message) = titles::save(host, &id, &field, &req.payload).await {
                return Ok(failed(message));
            }
        }
        _ => {
            if req.action_id == "pick_thread" && id.is_some() {
                studio.selected_session_id = id;
                studio.active_view = state::CHAT.into();
            }
            ui.search_open = false;
            ui.rename = None;
            ui.sign_out_confirm = None;
            if was_open || req.action_id == "pick_thread" {
                studio.search_query.clear();
            }
        }
    }
    if !ui.search_open && ui.rename.is_none() {
        ui.search_epoch = ui.search_epoch.wrapping_add(1);
        ui.search_cursor = 0;
    }
    state::save_sidebar_ui(host, &ui).await?;
    state::save(host, &studio).await?;
    if was_open != ui.search_open {
        bindings(host, ui.search_open).await;
    }
    state::emit_updated(host).await?;
    Ok(done(Value::Null))
}

async fn new_thread<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let project = state::payload_string(payload, "project_id").unwrap_or_default();
    if !project.is_empty()
        && let Err(error) = host
            .call(services::PROJECTS, "select", json!({"project_id": project}))
            .await
    {
        return Ok(failed(error.message));
    }
    let mut studio = state::load(host).await?;
    let mut ui = state::load_sidebar_ui(host).await;
    if let Some(undo) = ui.undo.as_mut().filter(|undo| undo.reopen) {
        undo.reopen = false;
        state::save_sidebar_ui(host, &ui).await?;
    }
    if ui.search_open || ui.rename.is_some() || !studio.search_query.is_empty() {
        studio.search_query.clear();
        ui.search_epoch = ui.search_epoch.wrapping_add(1);
        ui.search_cursor = 0;
        ui.search_open = false;
        ui.rename = None;
        state::save_sidebar_ui(host, &ui).await?;
        bindings(host, false).await;
    }
    studio.selected_session_id = None;
    studio.active_view = state::CHAT.to_owned();
    studio.status_banner = None;
    state::save(host, &studio).await?;
    state::emit_updated(host).await?;
    Ok(done(json!({ "session_id": Value::Null })))
}

async fn toggle_archived<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    let mut ui = state::load_sidebar_ui(host).await;
    ui.archived_open = !ui.archived_open;
    state::save_sidebar_ui(host, &ui).await?;
    state::emit_rail_updated(host).await?;
    Ok(done(json!({ "archived_open": ui.archived_open })))
}

async fn delete_session<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let Some(id) = state::payload_string(payload, "session_id") else {
        return Ok(failed("missing session_id".to_owned()));
    };
    let request = DeleteSessionReq { id: id.clone() };
    call_void(host, services::SESSION, "delete_session", &request).await?;
    let mut ui = state::load_sidebar_ui(host).await;
    let clear_undo = ui.undo.as_ref().is_some_and(|undo| undo.session_id == id);
    if clear_undo {
        ui.undo = None;
    }
    let previous_len = ui.thread_order.len();
    ui.thread_order.retain(|thread| thread != &id);
    if ui.unpin(&id).is_some() || clear_undo || ui.thread_order.len() != previous_len {
        state::save_sidebar_ui(host, &ui).await?;
    }
    let mut studio = state::load(host).await?;
    if studio.selected_session_id.as_deref() == Some(id.as_str()) {
        studio.selected_session_id = None;
        state::save(host, &studio).await?;
    }
    state::emit_updated(host).await?;
    Ok(done(json!({ "deleted": id })))
}

async fn request_sign_out<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let pending: state::PendingSignOut = decode(payload.clone())?;
    let mut ui = state::load_sidebar_ui(host).await;
    let was_search = ui.search_open;
    ui.search_open = false;
    ui.rename = None;
    ui.sign_out_confirm = Some(pending);
    state::save_sidebar_ui(host, &ui).await?;
    if was_search {
        bindings(host, false).await;
    }
    state::emit_updated(host).await?;
    Ok(done(json!({ "confirming_sign_out": true })))
}

async fn cancel_sign_out<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    let mut ui = state::load_sidebar_ui(host).await;
    ui.sign_out_confirm = None;
    state::save_sidebar_ui(host, &ui).await?;
    state::emit_updated(host).await?;
    Ok(done(json!({ "cancelled": true })))
}

async fn confirm_sign_out<H: Host>(
    host: &H,
    client_context: Option<UiClientContext>,
) -> Result<UiActionRes, HostError> {
    let mut ui = state::load_sidebar_ui(host).await;
    let Some(pending) = ui.sign_out_confirm.take() else {
        return Ok(done(Value::Null));
    };
    state::save_sidebar_ui(host, &ui).await?;
    let req = UiActionReq {
        surface_id: ID.to_owned(),
        plugin_id: pending.plugin_id,
        service: pending.service.clone(),
        action_id: pending.action_id,
        payload: Value::Null,
    };
    let action = UiClientRequest {
        request: req,
        client_context,
    };
    let result = call_json::<_, _, UiActionRes>(host, &pending.service, "ui_action", &action).await;
    state::emit_updated(host).await?;
    match result {
        Ok(res) => Ok(res),
        Err(error) => Ok(failed(error.message)),
    }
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

async fn set_zone_filter(host: &impl Host, payload: &Value) -> Result<UiActionRes, HostError> {
    let mut ui = state::load_sidebar_ui(host).await;
    ui.zone_filter = state::payload_string(payload, "zone_id").filter(|v| !v.is_empty());
    state::save_sidebar_ui(host, &ui).await?;
    state::emit_rail_updated(host).await?;
    Ok(done(Value::Null))
}

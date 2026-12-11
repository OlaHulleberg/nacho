use nacho_contracts::services;
use nacho_contracts::session::{DeleteSessionReq, SetArchivedReq};
use nacho_contracts::timer::ScheduleTimerReq;
use nacho_contracts::ui::{
    KeybindingScope, RegisterKeybindingsReq, UiActionReq, UiActionRes, UiKeybinding,
};
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_void, decode, encode};
use crate::manifest::{ID, SERVICE};
use crate::render;
use crate::state;

pub(crate) const PRIORITY: i32 = 100;
pub(crate) const ARCHIVE_DONE_TOPIC: &str = "ui.sidebar.archive_done";
const ARCHIVE_ANIM_MS: u64 = 210;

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
    let keybindings = RegisterKeybindingsReq {
        plugin_id: ID.to_owned(),
        bindings: vec![
            UiKeybinding {
                id: "nacho.ui.sidebar.search".to_owned(),
                plugin_id: ID.to_owned(),
                chord: "cmd+k".to_owned(),
                scope: KeybindingScope::Global,
                service: SERVICE.into(),
                action_id: "open_search".into(),
                payload: Value::Null,
                priority: 0,
            },
            UiKeybinding {
                id: "nacho.ui.sidebar.new-thread".to_owned(),
                plugin_id: ID.to_owned(),
                chord: "cmd+n".to_owned(),
                scope: KeybindingScope::Global,
                service: SERVICE.to_owned(),
                action_id: "new_thread".to_owned(),
                payload: json!({}),
                priority: 0,
            },
        ],
    };
    let _ = call_void(host, services::UI, "register_keybindings", &keybindings).await;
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
        "new_thread" => new_thread(host, &request.payload).await?,
        "open_search" | "close_modal" | "rename_thread" | "save_title" | "pick_thread" => {
            navigation(host, &request).await?
        }
        "archive_session" => archive_session(host, &request.payload).await?,
        "unarchive_session" => unarchive_session(host, &request.payload).await?,
        "toggle_archived" => toggle_archived(host).await?,
        "delete_session" => delete_session(host, &request.payload).await?,
        "search_submit" => submit_search(host, &request.payload).await?,
        "set_search" => set_search(host, &request.payload).await?,
        "clear_search" => clear_search(host).await?,
        other => failed(format!("unsupported action {other}")),
    };
    encode(&response)
}

async fn navigation<H: Host>(host: &H, req: &UiActionReq) -> Result<UiActionRes, HostError> {
    let mut ui = state::load_sidebar_ui(host).await;
    let mut studio = state::load(host).await?;
    let id = state::payload_string(&req.payload, "session_id");
    match req.action_id.as_str() {
        "open_search" => {
            ui.search_open = true;
            ui.rename = None;
            studio.preferences.remove("focus");
            studio.active_view = state::CHAT.into();
        }
        "rename_thread" => ui.rename = id,
        "save_title" => {
            let Some(id) = ui.rename.take() else {
                return Ok(failed("No thread selected".into()));
            };
            let field = format!("title-{id}");
            let title = req.payload["fields"][&field]
                .as_str()
                .or_else(|| req.payload["value"].as_str())
                .unwrap_or_default()
                .trim();
            if title.is_empty() {
                return Ok(failed("Enter a title".into()));
            }
            studio
                .preferences
                .entry("thread_titles")
                .or_insert_with(|| json!({}))[&id] = json!(title.chars().take(160).collect::<String>());
        }
        _ => {
            if req.action_id == "pick_thread" && id.is_some() {
                studio.selected_session_id = id;
                studio.active_view = state::CHAT.into();
            }
            ui.search_open = false;
            ui.rename = None;
            if !studio.search_query.is_empty() {
                studio.search_query.clear();
                ui.search_epoch = ui.search_epoch.wrapping_add(1);
            }
        }
    }
    state::save_sidebar_ui(host, &ui).await?;
    state::save(host, &studio).await?;
    state::emit_updated(host).await?;
    Ok(done(Value::Null))
}

async fn new_thread<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    if let Some(project) = state::payload_string(payload, "project_id") {
        let result = host
            .call(services::PROJECTS, "select", json!({"project_id":project}))
            .await;
        if let Err(error) = result
            && !project.is_empty()
        {
            return Ok(failed(error.message));
        }
    }
    let mut studio = state::load(host).await?;
    let mut ui = state::load_sidebar_ui(host).await;
    let mut ui_changed = false;
    if ui.search_open {
        ui.search_open = false;
        ui_changed = true;
    }
    if !studio.search_query.is_empty() {
        studio.search_query.clear();
        ui.search_epoch = ui.search_epoch.wrapping_add(1);
        ui_changed = true;
    }
    if ui_changed {
        state::save_sidebar_ui(host, &ui).await?;
    }
    studio.selected_session_id = None;
    studio.active_view = state::CHAT.to_owned();
    studio.status_banner = None;
    state::save(host, &studio).await?;
    state::emit_updated(host).await?;
    Ok(done(json!({ "session_id": Value::Null })))
}

pub(crate) async fn on_event<H: Host>(host: &H, topic: &str, data: Value) {
    if topic != ARCHIVE_DONE_TOPIC {
        return;
    }
    if let Some(id) = state::payload_string(&data, "session_id") {
        let _ = finalize_archive(host, &id).await;
    }
}

async fn archive_session<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let Some(id) = state::payload_string(payload, "session_id") else {
        return Ok(failed("missing session_id".to_owned()));
    };
    let mut ui = state::load_sidebar_ui(host).await;
    ui.archiving_session_id = Some(id.clone());
    let _ = state::save_sidebar_ui(host, &ui).await;
    let _ = state::emit_updated(host).await;
    let timer = ScheduleTimerReq {
        timer_id: Some(format!("archive-{id}")),
        delay_ms: ARCHIVE_ANIM_MS,
        topic: ARCHIVE_DONE_TOPIC.to_owned(),
        payload: json!({ "session_id": id }),
        owner_plugin_id: ID.to_owned(),
    };
    if call_void(host, services::TIMER, "schedule", &timer)
        .await
        .is_ok()
    {
        return Ok(done(json!({ "archiving": id })));
    }
    finalize_archive(host, &id).await?;
    Ok(done(json!({ "archived": id })))
}

async fn finalize_archive<H: Host>(host: &H, id: &str) -> Result<(), HostError> {
    let request = SetArchivedReq {
        id: id.to_owned(),
        archived: true,
    };
    let result = call_void(host, services::SESSION, "set_archived", &request).await;
    let mut ui = state::load_sidebar_ui(host).await;
    if ui.archiving_session_id.as_deref() == Some(id) {
        ui.archiving_session_id = None;
        let _ = state::save_sidebar_ui(host, &ui).await;
    }
    result?;
    let mut studio = state::load(host).await?;
    if studio.selected_session_id.as_deref() == Some(id) {
        studio.selected_session_id = None;
        state::save(host, &studio).await?;
    }
    state::emit_updated(host).await?;
    Ok(())
}

async fn unarchive_session<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let Some(id) = state::payload_string(payload, "session_id") else {
        return Ok(failed("missing session_id".to_owned()));
    };
    let request = SetArchivedReq {
        id: id.clone(),
        archived: false,
    };
    call_void(host, services::SESSION, "set_archived", &request).await?;
    state::emit_updated(host).await?;
    Ok(done(json!({ "unarchived": id })))
}

async fn toggle_archived<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    let mut ui = state::load_sidebar_ui(host).await;
    ui.archived_open = !ui.archived_open;
    state::save_sidebar_ui(host, &ui).await?;
    state::emit_updated(host).await?;
    Ok(done(json!({ "archived_open": ui.archived_open })))
}

async fn delete_session<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let Some(id) = state::payload_string(payload, "session_id") else {
        return Ok(failed("missing session_id".to_owned()));
    };
    let request = DeleteSessionReq { id: id.clone() };
    call_void(host, services::SESSION, "delete_session", &request).await?;
    let mut studio = state::load(host).await?;
    if studio.selected_session_id.as_deref() == Some(id.as_str()) {
        studio.selected_session_id = None;
        state::save(host, &studio).await?;
    }
    state::emit_updated(host).await?;
    Ok(done(json!({ "deleted": id })))
}

fn extract_search_text(payload: &Value) -> Option<String> {
    payload
        .get("field_id")
        .and_then(Value::as_str)
        .and_then(|field| state::payload_string(&payload["fields"], field))
        .or_else(|| state::payload_string(&payload["fields"], "sidebar_search"))
        .or_else(|| state::payload_string(payload, "text"))
        .or_else(|| state::payload_string(payload, "value"))
}

async fn submit_search<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let mut studio = state::load(host).await?;
    let query = extract_search_text(payload)
        .unwrap_or_else(|| studio.search_query.clone())
        .trim()
        .to_lowercase();
    let mut sessions = render::load_sessions(host).await;
    render::navigation::apply_titles(&studio, &mut sessions);
    let projects = crate::projects::load(host).await;
    if let Some(session) = sessions.iter().find(|s| {
        !s.is_subagent() && render::matches_thread(s, projects.project_name_for(&s.id), &query)
    }) {
        studio.selected_session_id = Some(session.id.clone());
        studio.active_view = state::CHAT.into();
        studio.search_query.clear();
        let mut ui = state::load_sidebar_ui(host).await;
        ui.search_open = false;
        ui.search_epoch = ui.search_epoch.wrapping_add(1);
        state::save_sidebar_ui(host, &ui).await?;
        state::save(host, &studio).await?;
        state::emit_updated(host).await?;
        return Ok(done(Value::Null));
    }
    if let Some(project) = projects
        .projects
        .iter()
        .find(|p| p.name.to_lowercase().contains(&query))
    {
        return new_thread(host, &json!({"project_id":project.id})).await;
    }
    Ok(failed("No matching thread or project".into()))
}

async fn set_search<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let text = extract_search_text(payload).unwrap_or_default();
    let mut studio = state::load(host).await?;
    studio.search_query = text.clone();
    state::save(host, &studio).await?;
    state::emit_updated(host).await?;
    Ok(done(json!({ "search_query": text })))
}

async fn clear_search<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    let mut studio = state::load(host).await?;
    let mut ui = state::load_sidebar_ui(host).await;
    studio.search_query.clear();
    ui.search_epoch = ui.search_epoch.wrapping_add(1);
    state::save_sidebar_ui(host, &ui).await?;
    state::save(host, &studio).await?;
    state::emit_updated(host).await?;
    Ok(done(json!({ "search_query": "" })))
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
use nacho_contracts::ui::{UiActionReq, UiActionRes};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::compute;
use crate::host::{Host, HostError, call_json, call_void, decode, encode};
use crate::manifest::{ID, SERVICE};
use crate::render;
use crate::state::{self, CHAT};

pub(crate) const PRIORITY: i32 = 100;

#[derive(Debug, Default, Deserialize)]
struct ShellDrawerExt {
    id: String,
}

#[derive(Debug, Default, Deserialize)]
struct ShellExtRes {
    #[serde(default)]
    drawer_tabs: Vec<ShellDrawerExt>,
}

pub(crate) async fn mount<H: Host>(host: &H, scoped_invalidation: bool) -> Result<(), HostError> {
    let request = json!({
        "id": "nacho.ui.workbench.right-drawer",
        "plugin_id": ID,
        "service": SERVICE,
        "slot": "right_drawer",
        "priority": PRIORITY,
        "scoped_invalidation": scoped_invalidation
    });
    let _ = call_void(host, "service.ui.shell", "register_slot_provider", &request).await;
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
        "set_drawer" => set_drawer(host, &request.payload).await?,
        "select_file" => select_file(host, &request.payload).await?,
        "toggle_changes" => toggle_changes(host).await?,
        "toggle_previous_agents" => toggle_previous_agents(host).await?,
        "show_all_previous_agents" => show_all_previous_agents(host).await?,
        "sleep_compute" => sleep_compute(host, &request.payload).await?,
        "pull_changes" => pull_changes(host, &request.payload).await?,
        other => failed(format!("unsupported action {other}")),
    };
    encode(&response)
}

async fn toggle_previous_agents<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    let next = !state::load_prev_agents_expanded(host).await;
    state::save_prev_agents_expanded(host, next).await?;
    if !next {
        let _ = state::save_prev_agents_all(host, false).await;
    }
    state::emit_updated(host).await?;
    Ok(done(json!({ "previous_agents_expanded": next })))
}

async fn show_all_previous_agents<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    state::save_prev_agents_expanded(host, true).await?;
    state::save_prev_agents_all(host, true).await?;
    state::emit_updated(host).await?;
    Ok(done(json!({ "previous_agents_all": true })))
}

async fn toggle_changes<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    let mut studio = state::load(host).await?;
    let next = studio.selected_file.is_none() && !state::load_changes_expanded(host).await;
    state::save_changes_expanded(host, next).await?;
    if !next && studio.selected_file.take().is_some() {
        state::save(host, &studio).await?;
    }
    state::emit_updated(host).await?;
    Ok(done(json!({ "changes_expanded": next })))
}

async fn set_drawer<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let Some(drawer) = state::payload_string(payload, "drawer") else {
        return Ok(failed("missing drawer".to_owned()));
    };
    if !is_valid_drawer(host, &drawer).await {
        return Ok(failed(format!("unknown drawer {drawer}")));
    }
    let mut studio = state::load(host).await?;
    studio.drawer = drawer.clone();
    studio.active_view = CHAT.to_owned();
    state::save(host, &studio).await?;
    state::emit_updated(host).await?;
    Ok(done(json!({ "drawer": drawer })))
}

async fn is_valid_drawer<H: Host>(host: &H, drawer: &str) -> bool {
    if matches!(drawer, "changes" | "files" | "agents") {
        return true;
    }
    call_json::<_, _, ShellExtRes>(host, "service.ui.shell", "list_extensions", &Value::Null)
        .await
        .is_ok_and(|ext| ext.drawer_tabs.iter().any(|tab| tab.id == drawer))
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

async fn sleep_compute<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let session_id = match state::payload_string(payload, "session_id") {
        Some(sid) => sid,
        None => match state::load(host).await?.selected_session_id {
            Some(sid) => sid,
            None => return Ok(failed("no active session".to_owned())),
        },
    };
    let sandbox = payload["sandbox"].as_bool().unwrap_or_default();
    match compute::sleep(host, &session_id, sandbox).await {
        Ok(status) => {
            state::emit_updated(host).await?;
            Ok(done(json!({ "state": status.state })))
        }
        Err(err) => Ok(failed(err.message)),
    }
}

async fn pull_changes<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let session_id = match state::payload_string(payload, "session_id") {
        Some(sid) => sid,
        None => match state::load(host).await?.selected_session_id {
            Some(sid) => sid,
            None => return Ok(failed("no active session".to_owned())),
        },
    };
    match compute::pull_changes(host, &session_id).await {
        Ok(res) => {
            state::emit_updated(host).await?;
            Ok(UiActionRes {
                ok: true,
                message: res.message,
                data: json!({
                    "applied_files": res.applied_files,
                    "deleted_files": res.deleted_files,
                }),
            })
        }
        Err(err) => Ok(failed(err.message)),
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
use nacho_contracts::ui::{UiActionReq, UiActionRes};
use serde_json::{Value, json};

use crate::cache;
use crate::compute;
use crate::host::{Host, HostError, call_void, decode, encode};
use crate::manifest::{ID, REFRESH_TOPIC, SERVICE, SLOT_ID};
use crate::projects;
use crate::render::{self, LoadMode};
use crate::state::{self, CHAT};

pub(crate) const PRIORITY: i32 = 100;

pub(crate) async fn mount<H: Host>(host: &H, scoped_invalidation: bool) -> Result<(), HostError> {
    let request = json!({
        "id": "nacho.ui.workbench.right-drawer",
        "plugin_id": ID,
        "service": SERVICE,
        "slot": SLOT_ID,
        "priority": PRIORITY,
        "scoped_invalidation": scoped_invalidation
    });
    let _ = call_void(host, "service.ui.shell", "register_slot_provider", &request).await;
    Ok(())
}

pub(crate) async fn unmount<H: Host>(host: &H) -> Result<(), HostError> {
    cache::cancel_timers(host).await;
    Ok(())
}

pub(crate) async fn handle_event<H: Host>(
    host: &H,
    topic: &str,
    payload: Value,
) -> Result<(), HostError> {
    if topic == REFRESH_TOPIC {
        return cache::handle_refresh_event(host, payload).await;
    }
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
        "render_ui" => {
            let mode = if is_forced(&input) {
                LoadMode::Force
            } else {
                LoadMode::Swr
            };
            let client_context = decode(input["client_context"].clone())?;
            render::render(host, mode, client_context).await
        }
        "ui_action" => ui_action(host, decode(input)?).await,
        _ => Err(unknown(service, method)),
    }
}

fn is_forced(input: &Value) -> bool {
    input["force"] == true || input["refresh"] == true || input["force_refresh"] == true
}

async fn ui_action<H: Host>(host: &H, request: UiActionReq) -> Result<Value, HostError> {
    let response = match request.action_id.as_str() {
        "set_drawer" => set_drawer(host, &request.payload).await?,
        "select_file" => select_file(host, &request.payload).await?,
        "toggle_changes" => toggle_changes(host, &request.payload).await?,
        "toggle_lineage" => toggle_lineage(host).await?,
        "toggle_previous_agents" => toggle_previous_agents(host).await?,
        "show_all_previous_agents" => show_all_previous_agents(host).await?,
        "sleep_compute" => sleep_compute(host, &request.payload).await?,
        "pull_changes" => pull_changes(host, &request.payload).await?,
        "refresh" => refresh_workbench(host, &request.payload).await?,
        other => failed(format!("unsupported action {other}")),
    };
    encode(&response)
}

async fn refresh_workbench<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let studio = state::load_for_action(host, payload).await?;
    if !studio.accepts(payload) {
        return Ok(stale());
    }
    let view = projects::load(host, studio.selected_session_id.as_deref()).await;
    cache::force_refresh(host, &studio, &view).await?;
    Ok(done(json!({ "refreshed": true })))
}

async fn toggle_lineage<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    let next = !state::load_lineage_collapsed(host).await;
    state::save_lineage_collapsed(host, next).await?;
    state::emit_updated(host).await?;
    Ok(done(json!({ "lineage_collapsed": next })))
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

fn stale() -> UiActionRes {
    failed("The workbench has changed. Try again.".to_owned())
}

async fn toggle_changes<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let studio = state::load_for_action(host, payload).await?;
    if !studio.accepts(payload) {
        return Ok(stale());
    }
    let next = if studio.compact {
        let next = studio.selected_file.is_none() && !studio.changes_expanded;
        let fields = json!({"selected_file":null, "changes_expanded": next});
        if !state::save(host, studio, fields).await? {
            return Ok(stale());
        }
        next
    } else {
        let next = studio.selected_file.is_none() && !state::load_changes_expanded(host).await;
        if studio.selected_file.is_some()
            && !state::save(host, studio, json!({"selected_file": null})).await?
        {
            return Ok(stale());
        }
        state::save_changes_expanded(host, next).await?;
        next
    };
    state::emit_updated(host).await?;
    Ok(done(json!({ "changes_expanded": next })))
}

async fn set_drawer<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let Some(drawer) = state::payload_string(payload, "drawer") else {
        return Ok(failed("missing drawer".to_owned()));
    };
    if !render::is_valid_drawer(host, &drawer).await {
        return Ok(failed(format!("unknown drawer {drawer}")));
    }
    let studio = state::load_for_action(host, payload).await?;
    let mut fields = json!({"drawer":drawer});
    if !studio.compact {
        fields["active_view"] = json!(CHAT);
    }
    if !studio.accepts(payload) || !state::save(host, studio, fields).await? {
        return Ok(stale());
    }
    state::emit_updated(host).await?;
    Ok(done(json!({ "drawer": drawer })))
}

async fn select_file<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let Some(path) = state::payload_string(payload, "path") else {
        return Ok(failed("missing path".to_owned()));
    };
    let studio = state::load_for_action(host, payload).await?;
    if !studio.accepts(payload) || !state::save(host, studio, json!({"selected_file":path})).await?
    {
        return Ok(stale());
    }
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
            if !sandbox {
                cache::put_entry(host, &cache::compute_key(&session_id), &status).await;
            }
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
            cache::invalidate_session(host, &session_id).await;
            let view = projects::load(host, Some(&session_id)).await;
            if let Some(project) = view.active.as_ref() {
                cache::invalidate_project(host, &project.id).await;
            }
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

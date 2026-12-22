use nacho_contracts::timer::ScheduleTimerReq;
use nacho_contracts::topics;

use super::*;

const UNDO_WINDOW_MS: u64 = 5_000;

pub(super) async fn schedule_expiry<H: Host>(
    host: &H,
    expires_at_ms: u64,
) -> Result<(), HostError> {
    let remaining = expires_at_ms.saturating_sub(host.now_ms());
    let slide = remaining.saturating_sub(u64::from(state::UNDO_MOTION_MS));
    for (phase, delay_ms) in [("remove", remaining), ("slide", slide)] {
        if delay_ms == 0 {
            continue;
        }
        let timer = ScheduleTimerReq {
            timer_id: Some(format!("{ID}.undo.{phase}")),
            owner_plugin_id: ID.to_owned(),
            delay_ms,
            topic: topics::UI_UPDATED.to_owned(),
            payload: state::rail_update(),
        };
        call_void(host, services::TIMER, "schedule", &timer).await?;
    }
    Ok(())
}

async fn on_archive<H: Host>(
    host: &H,
    ui: &mut state::SidebarUiState,
    id: &str,
) -> Result<(), HostError> {
    let mut studio = state::load(host).await?;
    let reopen = studio.selected_session_id.as_deref() == Some(id);
    if reopen {
        studio.selected_session_id = None;
        state::save(host, &studio).await?;
    }
    ui.archive_revision = ui.archive_revision.wrapping_add(1);
    let undo = state::ArchiveUndo {
        session_id: id.to_owned(),
        reopen,
        pin_index: ui.unpin(id),
        expires_at_ms: host.now_ms().saturating_add(UNDO_WINDOW_MS),
    };
    ui.undo = schedule_expiry(host, undo.expires_at_ms)
        .await
        .is_ok()
        .then_some(undo);
    Ok(())
}

pub(super) async fn change<H: Host>(
    host: &H,
    request: &UiActionReq,
) -> Result<UiActionRes, HostError> {
    let Some(id) = state::payload_string(&request.payload, "session_id") else {
        return Ok(failed("Missing thread".into()));
    };
    let mut ui = state::load_sidebar_ui(host).await;
    let undo = request.action_id == "undo_archive";
    let archived = request.action_id == "archive_session";
    let current = ui.undo.as_ref().filter(|undo| undo.session_id == id);
    if undo
        && (current.is_none() || request.payload["revision"].as_u64() != Some(ui.archive_revision))
    {
        return Ok(done(Value::Null));
    }
    let change = SetArchivedReq {
        id: id.clone(),
        archived,
    };
    call_void(host, services::SESSION, "set_archived", &change).await?;
    if archived {
        on_archive(host, &mut ui, &id).await?;
    } else if let Some(previous) = current {
        if undo && let Some(index) = previous.pin_index {
            let pins = &mut ui.pinned_threads;
            pins.insert(index.min(pins.len()), id.clone());
        }
        if undo && previous.reopen {
            let mut studio = state::load(host).await?;
            if studio.selected_session_id.is_none() && studio.active_view == state::CHAT {
                studio.selected_session_id = Some(id.clone());
                state::save(host, &studio).await?;
            }
        }
        ui.undo = None;
    }
    state::save_sidebar_ui(host, &ui).await?;
    state::emit_updated(host).await?;
    Ok(done(if archived {
        json!({"archived":id})
    } else {
        json!({"unarchived":id})
    }))
}

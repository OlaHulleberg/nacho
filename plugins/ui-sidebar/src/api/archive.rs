use super::*;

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
        let mut studio = state::load(host).await?;
        let reopen = studio.selected_session_id.as_ref() == Some(&id);
        if reopen {
            studio.selected_session_id = None;
            state::save(host, &studio).await?;
            let _ = host
                .call(services::PROJECTS, "select", json!({"project_id": ""}))
                .await;
        }
        ui.archive_revision = ui.archive_revision.wrapping_add(1);
        ui.undo = Some(state::ArchiveUndo {
            session_id: id.clone(),
            reopen,
        });
    } else if let Some(previous) = current {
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

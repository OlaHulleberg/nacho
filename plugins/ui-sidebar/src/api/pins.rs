use nacho_contracts::session::{GetSessionReq, GetSessionRes, ListSessionsRes};

use super::*;

pub(super) async fn change<H: Host>(
    host: &H,
    request: &UiActionReq,
) -> Result<UiActionRes, HostError> {
    let payload = &request.payload;
    let (source, target) = if request.action_id == "reorder_pinned_thread" {
        let Some(target) = active_thread_id(host, &payload["target"]).await? else {
            return Ok(failed("Missing active drop target".into()));
        };
        (&payload["dragged"], Some(target))
    } else {
        (payload, None)
    };
    let Some(id) = active_thread_id(host, source).await? else {
        return Ok(failed("Thread is not active".into()));
    };
    let mut ui = state::load_sidebar_ui(host).await;
    let pins = &mut ui.pinned_threads;
    if let Some(target) = target {
        let from = pins.iter().position(|pin| pin == id);
        let to = pins.iter().position(|pin| pin == target);
        let (Some(from), Some(to)) = (from, to) else {
            return Ok(failed("Only pinned threads can be reordered".into()));
        };
        if from == to {
            return Ok(done(Value::Null));
        }
        let moved = pins.remove(from);
        pins.insert(to, moved);
    } else if request.action_id == "pin_thread" {
        if pins.iter().any(|pin| pin == id) {
            return Ok(done(Value::Null));
        }
        pins.push(id.to_owned());
    } else if ui.unpin(id).is_none() {
        return Ok(done(Value::Null));
    }
    state::save_sidebar_ui(host, &ui).await?;
    state::emit_rail_updated(host).await?;
    Ok(done(Value::Null))
}

pub(super) async fn reorder_thread<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let list: ListSessionsRes =
        call_json(host, services::SESSION, "list_sessions", &Value::Null).await?;
    let mut ui = state::load_sidebar_ui(host).await;
    let mut threads: Vec<_> = list.sessions.iter().filter(|s| !s.is_subagent()).collect();
    ui.sort_threads(&mut threads);
    let position = |item: &Value| {
        let id = item["session_id"].as_str()?;
        if id.trim().is_empty() || ui.pinned_threads.iter().any(|pin| pin == id) {
            return None;
        }
        threads.iter().position(|s| s.id == id && !s.archived)
    };
    let (Some(from), Some(to)) = (position(&payload["dragged"]), position(&payload["target"]))
    else {
        return Ok(failed(
            "Only active, unpinned threads can be reordered".into(),
        ));
    };
    if from == to {
        return Ok(done(Value::Null));
    }
    let moved = threads.remove(from);
    threads.insert(to, moved);
    ui.thread_order = threads.into_iter().map(|s| s.id.clone()).collect();
    state::save_sidebar_ui(host, &ui).await?;
    state::emit_rail_updated(host).await?;
    Ok(done(Value::Null))
}

async fn active_thread_id<'a, H: Host>(
    host: &H,
    payload: &'a Value,
) -> Result<Option<&'a str>, HostError> {
    let Some(id) = payload["session_id"]
        .as_str()
        .filter(|id| !id.trim().is_empty())
    else {
        return Ok(None);
    };
    let req = GetSessionReq { id: id.to_owned() };
    let res: GetSessionRes = call_json(host, services::SESSION, "get_session", &req).await?;
    Ok(res
        .session
        .filter(|s| !s.archived && !s.is_subagent())
        .map(|_| id))
}

use super::*;
use crate::host::join2;
use crate::render::search::{Match, index};

fn extract_search_text(payload: &Value) -> Option<String> {
    payload
        .get("field_id")
        .and_then(Value::as_str)
        .and_then(|field| state::payload_string(&payload["fields"], field))
        .or_else(|| state::payload_string(&payload["fields"], "sidebar_search"))
        .or_else(|| state::payload_string(payload, "text"))
        .or_else(|| state::payload_string(payload, "value"))
}

pub(super) async fn navigate<H: Host>(
    host: &H,
    req: &UiActionReq,
) -> Result<UiActionRes, HostError> {
    let mut ui = state::load_sidebar_ui(host).await;
    let submit = req.action_id == "search_submit";
    if !submit && !ui.search_open {
        return Ok(done(Value::Null));
    }
    let studio = state::load(host).await?;
    let query = extract_search_text(&req.payload).unwrap_or_else(|| studio.search_query.clone());
    let (mut sessions, projects) =
        join2(render::load_sessions(host), crate::projects::load(host)).await;
    render::navigation::apply_titles(&studio, &mut sessions);
    let mut hits = index(&sessions, &projects, &query);
    if !ui.search_open {
        hits.retain(|hit| matches!(hit, Match::Thread(s,_) if !s.archived));
    }
    if hits.is_empty() {
        if query != studio.search_query {
            return update(host, req).await;
        }
        return Ok(done(Value::Null));
    }
    let last = hits.len() - 1;
    let cursor = if query != studio.search_query {
        0
    } else {
        ui.search_cursor.min(last)
    };
    if submit {
        return match hits[cursor] {
            Match::Workspace(p) => new_thread(host, &json!({"project_id":p.id})).await,
            Match::Thread(s, _) => {
                let pick = UiActionReq {
                    action_id: "pick_thread".into(),
                    payload: json!({"session_id":s.id}),
                    ..req.clone()
                };
                navigation(host, &pick).await
            }
        };
    }
    ui.search_cursor = match req.action_id.as_str() {
        "search_next" => (cursor + 1).min(last),
        "search_previous" => cursor.saturating_sub(1),
        _ => req.payload["index"].as_u64().unwrap_or_default() as usize,
    }
    .min(last);
    state::save_sidebar_ui(host, &ui).await?;
    state::emit_rail_updated(host).await?;
    Ok(done(Value::Null))
}

pub(super) async fn update<H: Host>(host: &H, req: &UiActionReq) -> Result<UiActionRes, HostError> {
    let mut studio = state::load(host).await?;
    let mut ui = state::load_sidebar_ui(host).await;
    if req.action_id == "clear_search" {
        studio.search_query.clear();
        ui.search_epoch = ui.search_epoch.wrapping_add(1);
    } else {
        studio.search_query = extract_search_text(&req.payload).unwrap_or_default();
    }
    ui.search_cursor = 0;
    state::save_sidebar_ui(host, &ui).await?;
    state::save(host, &studio).await?;
    state::emit_rail_updated(host).await?;
    Ok(done(json!({ "search_query": studio.search_query })))
}

use super::{DENIED, Db, Failure, Result, STORAGE, edge};
use serde_json::{Value, json};
use worker::{Request, Response, State, WebSocketPair};

pub(super) fn open(state: &State, req: &Request) -> Result<Response> {
    let db = Db(state.storage().sql());
    let id = req
        .headers()
        .get(edge::DEVICE)
        .map_err(|_| DENIED)?
        .ok_or(DENIED)?;
    db.active(&id)?;
    if !req
        .headers()
        .get("Upgrade")
        .map_err(|_| DENIED)?
        .is_some_and(|value| value.eq_ignore_ascii_case("websocket"))
    {
        return Err(Failure(426, "websocket_required"));
    }
    let hello = json!({
        "type": "hello", "rev": db.rev()?, "active_sessions": db.active_sessions(edge::now())?
    });
    let pair = WebSocketPair::new().map_err(|_| STORAGE)?;
    state.accept_websocket_with_tags(&pair.server, &[&id]);
    pair.server.send(&hello).map_err(|_| STORAGE)?;
    Response::from_websocket(pair.client).map_err(|_| STORAGE)
}

pub(super) fn broadcast(state: &State, frame: Value, sender: Option<&str>) {
    let text = frame.to_string();
    for ws in state.get_websockets() {
        if sender.is_some_and(|id| state.get_tags(&ws).iter().any(|tag| tag == id)) {
            continue;
        }
        let _ = ws.send_with_str(&text);
    }
}

pub(super) fn revoke(state: &State, id: &str) {
    for ws in state.get_websockets_with_tag(id) {
        let _ = ws.close(Some(4001), Some("device_revoked"));
    }
}

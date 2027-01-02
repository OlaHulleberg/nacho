use super::{DENIED, Db, Failure, Result, STORAGE, edge, relay};
use serde_json::{Value, json};
use worker::{Request, Response, State, WebSocket, WebSocketPair};

pub(super) fn require_upgrade(req: &Request) -> Result<()> {
    req.headers()
        .get("Upgrade")
        .map_err(|_| DENIED)?
        .filter(|value| value.eq_ignore_ascii_case("websocket"))
        .map(|_| ())
        .ok_or(Failure(426, "websocket_required"))
}

pub(super) fn open(state: &State, req: &Request) -> Result<Response> {
    let db = Db(state.storage().sql());
    let id = super::routes::resolve_device(&db, req)?;
    require_upgrade(req)?;
    let hello = json!({
        "type": "hello", "rev": db.rev()?, "active_sessions": db.active_sessions(edge::now(), None)?
    });
    let pair = WebSocketPair::new().map_err(|_| STORAGE)?;
    state.accept_websocket_with_tags(&pair.server, &[&id]);
    pair.server.send(&hello).map_err(|_| STORAGE)?;
    Response::from_websocket(pair.client).map_err(|_| STORAGE)
}

pub(super) fn broadcast(state: &State, frame: Value, sender: Option<&str>) {
    let text = frame.to_string();
    for ws in state.get_websockets() {
        let tags = state.get_tags(&ws);
        if tags
            .iter()
            .any(|tag| tag == relay::TAG || sender == Some(tag.as_str()))
        {
            continue;
        }
        let _ = ws.send_with_str(&text);
    }
}

pub(super) fn close_revoked(ws: &WebSocket) {
    relay::on_close(ws);
    let _ = ws.close(Some(4001), Some("device_revoked"));
}

pub(super) fn revoke(state: &State, id: &str) {
    for ws in state.get_websockets_with_tag(id) {
        close_revoked(&ws);
    }
}

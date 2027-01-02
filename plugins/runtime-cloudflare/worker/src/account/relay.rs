use std::cmp::Reverse;

use nacho_contracts::plugin_abi::{PluginCallReq, PluginRecord};
use nacho_contracts::relay::{RelayError, RelayFrame};
use nacho_kernel::{KernelError, Payload};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use worker::{Env, Request, Response, State, WebSocket, WebSocketIncomingMessage, WebSocketPair};

use super::devices::hex;
use super::{DENIED, Db, Failure, INVALID, Result, STORAGE, edge, valid_key, watch};
use crate::plugin_proxy::{self, EventBody, RelayCall, RelayEvents, WireEvent, WirePayload};
use crate::worker_app::{UI_OBJECT, json_response, worker_failure};
use crate::{deadline, plugin_store};

mod pending;
use pending::{Reply, Waiter, offline};

pub(super) const TAG: &str = "relay";
pub(super) const SOCKET_PATH: &str = "/devices/ws";
pub(super) const ARTIFACT_PREFIX: &str = "/devices/plugins/";
const CALL_MS: u64 = 30_000;
const DEVICE_PREFIX: &str = "dev_";
const NOT_FOUND: Failure = Failure(404, "not_found");

#[derive(Serialize, Deserialize)]
struct Attachment {
    enrolled_id: String,
    alias: Option<String>,
    connection: String,
    connected_ms: i64,
}

impl Attachment {
    fn read(ws: &WebSocket) -> Option<Self> {
        ws.deserialize_attachment().ok().flatten()
    }

    fn accepts(&self, device_id: Option<&str>) -> bool {
        device_id.is_none_or(|id| id == self.enrolled_id || self.alias.as_deref() == Some(id))
    }

    fn offer(&self, ws: &WebSocket, records: &[PluginRecord]) -> Result<()> {
        let plugins = records
            .iter()
            .filter(|record| self.accepts(record.device_id.as_deref()))
            .map(|record| PluginRecord {
                device_id: None,
                ..record.clone()
            })
            .collect();
        ws.send(&RelayFrame::Plugins { plugins })
            .map_err(|_| STORAGE)
    }
}

fn timed_out() -> KernelError {
    KernelError::plugin("timeout", "The relayed call timed out")
}

fn connected(state: &State, device_id: Option<&str>) -> Vec<(Attachment, WebSocket)> {
    let mut sockets: Vec<_> = state
        .get_websockets_with_tag(TAG)
        .into_iter()
        .filter_map(|ws| Attachment::read(&ws).map(|attachment| (attachment, ws)))
        .filter(|(attachment, _)| attachment.accepts(device_id))
        .collect();
    sockets.sort_by_key(|(attachment, _)| Reverse(attachment.connected_ms));
    sockets
}

pub(super) fn open(state: &State, req: &Request) -> Result<Response> {
    let db = Db(state.storage().sql());
    let enrolled_id = super::routes::resolve_device(&db, req)?;
    watch::require_upgrade(req)?;
    let attachment = Attachment {
        enrolled_id,
        alias: None,
        connection: hex::<16>()?,
        connected_ms: edge::now(),
    };
    let pair = WebSocketPair::new().map_err(|_| STORAGE)?;
    state.accept_websocket_with_tags(&pair.server, &[&attachment.enrolled_id, TAG]);
    pair.server
        .serialize_attachment(&attachment)
        .map_err(|_| STORAGE)?;
    Response::from_websocket(pair.client).map_err(|_| STORAGE)
}

pub(super) async fn download_plugin(
    state: &State,
    env: &Env,
    req: &Request,
    path: &str,
) -> Result<Response> {
    let sha256 = {
        let db = Db(state.storage().sql());
        super::routes::resolve_device(&db, req)?;
        let sha256 = path
            .strip_prefix(ARTIFACT_PREFIX)
            .and_then(|name| name.strip_suffix(".wasm"))
            .filter(|hash| hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or(NOT_FOUND)?;
        let records = db.client_plugins()?;
        if !records.iter().any(|record| record.sha256 == sha256) {
            return Err(NOT_FOUND);
        }
        sha256
    };
    let bytes = plugin_store::get_wasm(env, sha256).await.map_err(|error| {
        worker::console_warn!("Plugin artifact {} unavailable: {}", sha256, error);
        Failure(500, "plugin_artifact")
    })?;
    let mut response = Response::from_bytes(bytes).map_err(|_| STORAGE)?;
    for (name, value) in [
        ("content-type", "application/wasm"),
        ("cache-control", "no-store"),
    ] {
        response
            .headers_mut()
            .set(name, value)
            .map_err(|_| STORAGE)?;
    }
    Ok(response)
}

pub(super) fn notify_plugins(state: &State) {
    let records = match Db(state.storage().sql()).client_plugins() {
        Ok(records) => records,
        Err(Failure(_, error)) => {
            worker::console_warn!("Relay plugin update failed: {}", error);
            return;
        }
    };
    for (attachment, ws) in connected(state, None) {
        let _ = attachment.offer(&ws, &records);
    }
}

pub(super) async fn internal(state: &State, req: &mut Request) -> Result<Response> {
    if plugin_proxy::inbound_hop(req).is_none() {
        return Err(NOT_FOUND);
    }
    let result = match req.path().as_str() {
        plugin_proxy::RELAY_CALL_PATH => call(state, req).await,
        plugin_proxy::RELAY_EVENT_PATH => event(state, req).await,
        _ => return Err(NOT_FOUND),
    };
    result
        .or_else(|error| plugin_proxy::error_response(&error))
        .map_err(|_| STORAGE)
}

async fn read<T: DeserializeOwned>(req: &mut Request) -> std::result::Result<T, KernelError> {
    let text = req.text().await.map_err(worker_failure)?;
    serde_json::from_str(&text).map_err(|e| KernelError::Serialization(e.to_string()))
}

async fn call(state: &State, req: &mut Request) -> std::result::Result<Response, KernelError> {
    let RelayCall { device_id, call } = read(req).await?;
    let id = hex::<16>().map_err(|Failure(_, code)| KernelError::plugin(code, "No call id"))?;
    let frame = RelayFrame::Call {
        id: id.clone(),
        request: call,
    };
    let (attachment, _) = connected(state, device_id.as_deref())
        .into_iter()
        .find(|(_, ws)| ws.send(&frame).is_ok())
        .ok_or_else(offline)?;
    let output = deadline::within(CALL_MS, Waiter::new(id, attachment.connection))
        .await
        .unwrap_or_else(|| Err(timed_out()))?;
    json_response(&output, 200)
}

async fn event(state: &State, req: &mut Request) -> std::result::Result<Response, KernelError> {
    let RelayEvents { device_id, events } = read(req).await?;
    let sockets = connected(state, device_id.as_deref());
    for WireEvent { topic, payload } in events {
        let frame = RelayFrame::Event {
            topic,
            content_type: plugin_proxy::strip_relayed(&payload.content_type).to_owned(),
            body_base64: payload.body_base64,
        };
        for (_, ws) in &sockets {
            let _ = ws.send(&frame);
        }
    }
    json_response(&json!({"ok": true}), 200)
}

pub(crate) fn on_close(ws: &WebSocket) {
    if let Some(attachment) = Attachment::read(ws) {
        pending::disconnect(&attachment.connection);
    }
}

pub(crate) fn on_message(
    state: &State,
    env: &Env,
    ws: WebSocket,
    message: WebSocketIncomingMessage,
) {
    if !state.get_tags(&ws).iter().any(|tag| tag == TAG) {
        return;
    }
    let Some(attachment) = Attachment::read(&ws) else {
        return;
    };
    let db = Db(state.storage().sql());
    if db.active(&attachment.enrolled_id) == Err(DENIED) {
        watch::close_revoked(&ws);
        return;
    }
    let frame = match message {
        WebSocketIncomingMessage::String(text) => serde_json::from_str(&text),
        WebSocketIncomingMessage::Binary(bytes) => serde_json::from_slice(&bytes),
    };
    let handled = match frame {
        Ok(RelayFrame::Hello { device_id }) => hello(&db, &ws, attachment, device_id),
        Ok(frame) => {
            receive(state, env, (ws, attachment), frame);
            Ok(())
        }
        Err(_) => Err(INVALID),
    };
    if let Err(Failure(_, error)) = handled {
        worker::console_warn!("Relay frame rejected: {}", error);
    }
}

fn hello(db: &Db, ws: &WebSocket, mut attachment: Attachment, alias: String) -> Result<()> {
    let impersonates = alias.starts_with(DEVICE_PREFIX) && alias != attachment.enrolled_id;
    if impersonates || !valid_key(&alias) {
        return Err(INVALID);
    }
    attachment.alias = Some(alias);
    ws.serialize_attachment(&attachment).map_err(|_| STORAGE)?;
    attachment.offer(ws, &db.client_plugins()?)
}

fn receive(state: &State, env: &Env, (ws, attachment): (WebSocket, Attachment), frame: RelayFrame) {
    match frame {
        RelayFrame::Result {
            id,
            content_type,
            body_base64,
            error,
        } => {
            let reply = match error {
                Some(RelayError { code, message }) => Err(KernelError::plugin(code, message)),
                None => Ok(WirePayload {
                    content_type,
                    body_base64,
                }),
            };
            pending::resolve(&attachment.connection, &id, reply);
        }
        RelayFrame::Call { id, request } => {
            let env = env.clone();
            state.wait_until(async move {
                let reply = deadline::within(CALL_MS, serve(&env, request))
                    .await
                    .unwrap_or_else(|| Err(timed_out()));
                let _ = ws.send(&result_frame(id, reply));
            });
        }
        RelayFrame::Emit {
            topic,
            content_type,
            body_base64,
        } => {
            let payload = WirePayload {
                content_type,
                body_base64,
            };
            let env = env.clone();
            state.wait_until(async move { emit(&env, WireEvent { topic, payload }).await });
        }
        RelayFrame::Hello { .. } | RelayFrame::Plugins { .. } | RelayFrame::Event { .. } => {}
    }
}

fn result_frame(id: String, reply: Reply) -> RelayFrame {
    let (payload, error) = match reply {
        Ok(payload) => (payload, None),
        Err(error) => (
            Payload::empty().into(),
            Some(plugin_proxy::relay_error(&error)),
        ),
    };
    RelayFrame::Result {
        id,
        content_type: payload.content_type,
        body_base64: payload.body_base64,
        error,
    }
}

async fn serve(env: &Env, request: PluginCallReq) -> Reply {
    let id = request.plugin_id;
    if !plugin_store::valid_id(&id) || plugin_store::is_reserved(&id) {
        return Err(KernelError::PluginNotFound(id));
    }
    let input = WirePayload {
        content_type: request.content_type,
        body_base64: request.body_base64,
    }
    .try_into()?;
    plugin_proxy::forward(env, &id, (&request.service, &request.method), input)
        .await
        .map(Into::into)
}

async fn emit(env: &Env, event: WireEvent) {
    if !valid_key(&event.topic) {
        worker::console_warn!("Relay event rejected: invalid topic");
        return;
    }
    let body = EventBody {
        plugin_id: String::new(),
        sha256: String::new(),
        events: vec![event],
    };
    let send = plugin_proxy::post::<Value>(env, UI_OBJECT, plugin_proxy::EVENT_PATH, &body);
    if let Err(error) = send.await {
        worker::console_warn!("Relay event delivery failed: {}", error);
    }
}

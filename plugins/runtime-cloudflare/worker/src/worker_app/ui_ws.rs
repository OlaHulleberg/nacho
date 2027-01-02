use std::cell::Cell;
use std::collections::BTreeMap;
use std::rc::Rc;

use nacho_contracts::ui::{UiActionReq, UiActionRes, UiClientContext, UiUpdateReq, UiUpdateRes};
use nacho_contracts::{services, topics};
use nacho_kernel::{BoxFuture, Context, Kernel, KernelError, Manifest, Payload, PluginInstance};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use worker::send::SendWrapper;
use worker::{
    Env, Method, Request, RequestInit, Response, State, WebSocket, WebSocketIncomingMessage,
    WebSocketPair,
};

use super::{
    NOT_FOUND, NachoSessionDo, SESSION_BINDING, UI_OBJECT, client, json_failure, json_response,
    query_u64, read_json, worker_failure,
};
use crate::account::edge;
use crate::deadline;
use crate::github_authority::internal::{INTERNAL_HEADER, INTERNAL_VALUE};

const PLUGIN_ID: &str = "nacho.cf.ui-push";
const VERSION: &str = "0.1.0";
const TAG: &str = "ui";
const REVOKED: &str = "device_revoked";
const REVOKE_MS: u64 = 5_000;
const TOPICS: [&str; 3] = [
    topics::UI_UPDATED,
    topics::UI_PATCH,
    topics::UI_SLOT_UPDATED,
];
pub(super) const REVOKE_PATH: &str = "/internal/ui/revoke";

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
struct Attachment {
    version: u64,
    #[serde(default)]
    epoch: u64,
    #[serde(default)]
    client_context: Option<UiClientContext>,
}

impl Attachment {
    fn read(ws: &WebSocket) -> Option<Self> {
        ws.deserialize_attachment().ok().flatten()
    }

    fn save(&self, ws: &WebSocket) -> Result<(), KernelError> {
        ws.serialize_attachment(self).map_err(worker_failure)
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ClientFrame {
    Ping,
    Sync {
        #[serde(default)]
        since: Option<u64>,
        #[serde(default)]
        client_context: Option<UiClientContext>,
    },
    Action {
        #[serde(default)]
        id: Option<String>,
        action: UiActionReq,
    },
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ServerFrame<'a> {
    Pong,
    UiUpdate {
        update: &'a UiUpdateRes,
    },
    ActionResult {
        id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        result: Option<UiActionRes>,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
}

struct Delivery {
    version: u64,
    text: String,
}

impl Delivery {
    fn new(update: &UiUpdateRes) -> Result<Self, KernelError> {
        let version = match update {
            UiUpdateRes::Unchanged { version } => *version,
            UiUpdateRes::Patch { patch } => patch.version,
            UiUpdateRes::Snapshot { snapshot } => snapshot.version,
        };
        let text =
            serde_json::to_string(&ServerFrame::UiUpdate { update }).map_err(json_failure)?;
        Ok(Self { version, text })
    }

    fn send(&self, ws: &WebSocket, seen: &Attachment, epoch: u64) -> Result<(), KernelError> {
        if Attachment::read(ws).as_ref() != Some(seen) {
            return Ok(());
        }
        ws.send_with_str(&self.text).map_err(worker_failure)?;
        Attachment {
            version: self.version,
            epoch,
            client_context: seen.client_context.clone(),
        }
        .save(ws)
    }
}

pub(super) struct PushGate {
    epoch: u64,
    pending: Cell<bool>,
    flushing: Cell<bool>,
}

fn fresh_epoch() -> u64 {
    let mut bytes = [0u8; 8];
    if getrandom::fill(&mut bytes).is_ok() {
        u64::from_le_bytes(bytes).max(1)
    } else {
        (js_sys::Date::now() as u64).max(1)
    }
}

impl PushGate {
    pub(super) fn new() -> Self {
        Self {
            epoch: fresh_epoch(),
            pending: Cell::new(false),
            flushing: Cell::new(false),
        }
    }

    fn request(&self) -> bool {
        self.pending.set(true);
        !self.flushing.replace(true)
    }

    fn since(&self, seen: &Attachment) -> Option<u64> {
        (seen.epoch == self.epoch && seen.version > 0).then_some(seen.version)
    }
}

struct FlushGuard(Rc<PushGate>);

impl FlushGuard {
    fn take(&self) -> bool {
        self.0.pending.replace(false)
    }
}

impl Drop for FlushGuard {
    fn drop(&mut self) {
        self.0.flushing.set(false);
    }
}

async fn get_update(
    kernel: &Kernel,
    since_version: Option<u64>,
    client_context: Option<UiClientContext>,
) -> Result<UiUpdateRes, KernelError> {
    let request = UiUpdateReq {
        since_version,
        include_surfaces: Some(false),
        bypass_cache: false,
    };
    kernel
        .call_service(
            services::UI,
            "get_update",
            client::with_context(client_context, request)?,
        )
        .await?
        .parse_json()
}

async fn dispatch_action(
    kernel: &Kernel,
    client_context: Option<UiClientContext>,
    action: UiActionReq,
) -> Result<UiActionRes, KernelError> {
    kernel
        .call_service(
            services::UI,
            "dispatch_action",
            client::with_context(client_context, action)?,
        )
        .await?
        .parse_json()
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct GroupKey {
    client_context: String,
    since: Option<u64>,
}

type Groups = BTreeMap<GroupKey, Vec<(WebSocket, Attachment)>>;

fn grouped(state: &State, gate: &PushGate) -> Groups {
    let mut groups = Groups::new();
    for ws in state.get_websockets_with_tag(TAG) {
        let Some(seen) = Attachment::read(&ws) else {
            continue;
        };
        let key = GroupKey {
            client_context: json!(seen.client_context).to_string(),
            since: gate.since(&seen),
        };
        groups.entry(key).or_default().push((ws, seen));
    }
    groups
}

fn parse_frame(message: &WebSocketIncomingMessage) -> Option<ClientFrame> {
    match message {
        WebSocketIncomingMessage::String(text) => serde_json::from_str(text).ok(),
        WebSocketIncomingMessage::Binary(_) => None,
    }
}

impl NachoSessionDo {
    pub(super) async fn ui_ws(
        &self,
        kernel: &Kernel,
        req: &Request,
    ) -> Result<Response, KernelError> {
        let header = |name: &str| req.headers().get(name).map_err(worker_failure);
        if !header("Upgrade")?.is_some_and(|value| value.eq_ignore_ascii_case("websocket")) {
            return json_response(&json!({ "error": "websocket_required" }), 426);
        }
        let Some(device_id) = header(edge::DEVICE)?.filter(|id| !id.is_empty()) else {
            return json_response(&json!({ "error": "unauthorized" }), 401);
        };
        let seen = Attachment {
            version: query_u64(&req.url().map_err(worker_failure)?, "since"),
            epoch: self.ui_push.epoch,
            client_context: client::context(req)?,
        };
        let pair = WebSocketPair::new().map_err(worker_failure)?;
        self.state
            .accept_websocket_with_tags(&pair.server, &[&device_id, TAG]);
        if let Err(error) = self.sync_socket(kernel, &pair.server, &seen).await {
            let _ = pair.server.close(Some(1011), Some("ui_unavailable"));
            return Err(error);
        }
        Response::from_websocket(pair.client).map_err(worker_failure)
    }

    async fn sync_socket(
        &self,
        kernel: &Kernel,
        ws: &WebSocket,
        seen: &Attachment,
    ) -> Result<(), KernelError> {
        seen.save(ws)?;
        let since = self.ui_push.since(seen);
        let update = get_update(kernel, since, seen.client_context.clone()).await?;
        Delivery::new(&update)?.send(ws, seen, self.ui_push.epoch)
    }

    pub(super) async fn ui_ws_message(&self, ws: WebSocket, message: WebSocketIncomingMessage) {
        if !self.state.get_tags(&ws).iter().any(|tag| tag == TAG) {
            return;
        }
        let Some(frame) = parse_frame(&message) else {
            worker::console_warn!("UI frame rejected");
            return;
        };
        let handled = match frame {
            ClientFrame::Ping => ws.send(&ServerFrame::Pong).map_err(worker_failure),
            ClientFrame::Sync {
                since,
                client_context,
            } => self.ui_ws_sync(&ws, since, client_context).await,
            ClientFrame::Action { id, action } => self.ui_ws_action(&ws, id, action).await,
        };
        if let Err(error) = handled {
            worker::console_warn!("UI frame failed: {}", error);
        }
    }

    async fn ui_ws_sync(
        &self,
        ws: &WebSocket,
        since: Option<u64>,
        client_context: Option<UiClientContext>,
    ) -> Result<(), KernelError> {
        let kernel = self.kernel().await?;
        let mut seen = Attachment::read(ws).unwrap_or_default();
        if let Some(since) = since {
            seen.version = since;
        }
        if let Some(valid) = client_context.and_then(client::validate)
            && seen.client_context.as_ref() != Some(&valid)
        {
            seen.client_context = Some(valid);
            seen.version = 0;
        }
        self.sync_socket(&kernel, ws, &seen).await
    }

    async fn ui_ws_action(
        &self,
        ws: &WebSocket,
        id: Option<String>,
        action: UiActionReq,
    ) -> Result<(), KernelError> {
        let client_context = Attachment::read(ws).and_then(|seen| seen.client_context);
        let outcome = match self.kernel().await {
            Ok(kernel) => dispatch_action(&kernel, client_context, action).await,
            Err(error) => Err(error),
        };
        let (result, error) = match outcome {
            Ok(result) => (Some(result), None),
            Err(error) => (None, Some(error.to_string())),
        };
        let sent = ws.send(&ServerFrame::ActionResult { id, result, error });
        self.schedule_ui_push();
        sent.map_err(worker_failure)
    }

    fn schedule_ui_push(&self) {
        if self.state.get_websockets_with_tag(TAG).is_empty() || !self.ui_push.request() {
            return;
        }
        let host = self.clone();
        let guard = FlushGuard(self.ui_push.clone());
        self.state.wait_until(async move {
            while guard.take() {
                if let Err(error) = host.flush_ui().await {
                    worker::console_warn!("UI push failed: {}", error);
                }
            }
        });
    }

    async fn flush_ui(&self) -> Result<(), KernelError> {
        let kernel = self.kernel().await?;
        for (key, sockets) in grouped(&self.state, &self.ui_push) {
            let client_context = sockets
                .first()
                .and_then(|(_, seen)| seen.client_context.clone());
            let update = match get_update(&kernel, key.since, client_context).await {
                Ok(UiUpdateRes::Unchanged { .. }) => continue,
                Ok(update) => update,
                Err(error) => {
                    worker::console_warn!("UI push query failed: {}", error);
                    continue;
                }
            };
            let delivery = Delivery::new(&update)?;
            for (ws, seen) in &sockets {
                let _ = delivery.send(ws, seen, self.ui_push.epoch);
            }
        }
        Ok(())
    }

    pub(super) async fn ui_revoke(&self, req: &mut Request) -> Result<Response, KernelError> {
        let internal = req.headers().get(INTERNAL_HEADER).map_err(worker_failure)?;
        if req.method() != Method::Post || internal.as_deref() != Some(INTERNAL_VALUE) {
            return json_response(&json!({ "error": NOT_FOUND }), 404);
        }
        let input: Value = read_json(req).await?;
        if let Some(device_id) = input["device_id"].as_str().filter(|id| *id != TAG) {
            for ws in self.state.get_websockets_with_tag(device_id) {
                if self.state.get_tags(&ws).iter().any(|tag| tag == TAG) {
                    let _ = ws.close(Some(4001), Some(REVOKED));
                }
            }
        }
        json_response(&json!({ "ok": true }), 200)
    }
}

pub(super) async fn notify_revoked(env: &Env, response: &Response, probe: Option<Request>) {
    let Some(mut probe) = probe.filter(|_| response.status_code() == 200) else {
        return;
    };
    let Ok(body) = probe.json::<Value>().await else {
        return;
    };
    let Some(device_id) = body["device_id"].as_str() else {
        return;
    };
    let sent = deadline::within(REVOKE_MS, post_revoke(env, device_id)).await;
    if !matches!(sent, Some(Ok(()))) {
        worker::console_warn!("UI socket revocation was not confirmed");
    }
}

async fn post_revoke(env: &Env, device_id: &str) -> worker::Result<()> {
    let mut init = RequestInit::new();
    init.with_method(Method::Post);
    init.headers.set(INTERNAL_HEADER, INTERNAL_VALUE)?;
    init.headers.set("content-type", Payload::JSON)?;
    init.with_body(Some(json!({ "device_id": device_id }).to_string().into()));
    let url = format!("https://nacho.internal{REVOKE_PATH}");
    let req = Request::new_with_init(&url, &init)?;
    let stub = env
        .durable_object(SESSION_BINDING)?
        .id_from_name(UI_OBJECT)?
        .get_stub()?;
    let response = stub.fetch_with_request(req).await?;
    if response.status_code() != 200 {
        return Err(worker::Error::RustError(format!(
            "UI object returned {}",
            response.status_code()
        )));
    }
    Ok(())
}

pub(super) struct CfUiPushPlugin {
    host: SendWrapper<NachoSessionDo>,
}

impl CfUiPushPlugin {
    pub(super) fn new(host: NachoSessionDo) -> Self {
        Self {
            host: SendWrapper::new(host),
        }
    }
}

impl PluginInstance for CfUiPushPlugin {
    fn describe(&self) -> Manifest {
        Manifest {
            id: PLUGIN_ID.to_owned(),
            version: VERSION.to_owned(),
            provides: Vec::new(),
            requires: Vec::new(),
        }
    }

    fn mount<'a>(&'a self, ctx: Context, _: Payload) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            for topic in TOPICS {
                ctx.subscribe(topic)?;
            }
            Ok(())
        })
    }

    fn on_event<'a>(
        &'a self,
        _topic: &'a str,
        _data: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        self.host.schedule_ui_push();
        Box::pin(async { Ok(()) })
    }
}

use std::collections::BTreeMap;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use nacho_contracts::acp_remote::AcpProxyTurnReq;
use nacho_contracts::agent::ExternalSteerReq;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::state::ProxyState;

pub(crate) type Sender = mpsc::Sender<ExternalSteerReq>;
pub(crate) type Inbox = mpsc::Receiver<ExternalSteerReq>;

pub(crate) async fn submit(
    State(state): State<ProxyState>,
    headers: HeaderMap,
    Path(session_id): Path<String>,
    Json(req): Json<ExternalSteerReq>,
) -> Response {
    if !crate::is_authorized(&state, &headers) {
        return crate::unauthorized();
    }
    let has_prompt = !req.prompt.trim().is_empty() || !req.images.is_empty();
    if req.session_id != session_id
        || req.id.trim().is_empty()
        || req.id.len() > 128
        || has_prompt == req.answers.is_some()
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    Json(json!({"accepted":state.steer(req).await})).into_response()
}

pub(crate) struct Steering {
    pub rx: mpsc::Receiver<ExternalSteerReq>,
    pending: BTreeMap<String, String>,
    requests: BTreeMap<u64, String>,
    turn_id: u64,
    events: mpsc::UnboundedSender<Value>,
}

impl Steering {
    pub fn detached(tx: &mpsc::UnboundedSender<Value>) -> Self {
        Self {
            rx: mpsc::channel(1).1,
            pending: BTreeMap::new(),
            requests: BTreeMap::new(),
            turn_id: 0,
            events: tx.clone(),
        }
    }

    pub async fn open(
        state: &ProxyState,
        req: &AcpProxyTurnReq,
        events: &mpsc::UnboundedSender<Value>,
        supported: bool,
    ) -> Self {
        let rx = state
            .take_inbox(req)
            .await
            .unwrap_or_else(|| mpsc::channel(1).1);
        let mut driver = Self {
            rx,
            pending: BTreeMap::new(),
            requests: BTreeMap::new(),
            turn_id: req.turn_id,
            events: events.clone(),
        };
        if !supported {
            driver.reject_unsent();
        }
        driver
    }

    pub fn track(&mut self, req: &ExternalSteerReq, wire: String, rpc: Option<u64>) {
        if let Some(id) = rpc {
            self.requests.insert(id, wire.clone());
        }
        self.pending.insert(wire, req.id.clone());
    }

    pub fn expects(&self, wire: &str) -> bool {
        self.pending.contains_key(wire)
    }

    pub fn receipt(&mut self, wire: &str, delivered: bool) {
        if let Some(id) = self.pending.remove(wire) {
            self.requests.retain(|_, key| key != wire);
            let _ = self.events.send(json!({
                "type":"input_delivery","id":id,"turn_id":self.turn_id,"delivered":delivered
            }));
        }
    }

    pub fn rpc_reply(&mut self, value: &Value, acp: bool) -> bool {
        let Some(id) = value["id"].as_u64() else {
            return false;
        };
        let Some(wire) = self.requests.remove(&id) else {
            return false;
        };
        if value.get("error").is_some() || value["result"]["accepted"] == false {
            self.receipt(&wire, false);
        } else if acp {
            match value["result"]["outcome"].as_str() {
                Some("injected") => self.receipt(&wire, true),
                Some("promptRequired" | "failed") => self.receipt(&wire, false),
                _ => {}
            }
        }
        true
    }

    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    pub fn claude_update(&mut self, value: &Value) -> bool {
        let before = self.pending.len();
        if value["type"] == "command_lifecycle" {
            if let Some(id) = value["command_uuid"].as_str() {
                match value["state"].as_str() {
                    Some("started") => self.receipt(id, true),
                    Some("refused" | "discarded" | "cancelled") => self.receipt(id, false),
                    _ => {}
                }
            }
            return value["state"] == "started" && self.pending.len() < before;
        }
        if value["type"] == "user"
            && value["isReplay"] == true
            && let Some(id) = value["uuid"].as_str()
        {
            self.receipt(id, true);
        }
        if let Some(id) = value["user_message_uuid"].as_str() {
            self.receipt(id, true);
        }
        for id in value["user_message_uuids"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            self.receipt(id, true);
        }
        self.pending.len() < before
    }

    fn reject_unsent(&mut self) {
        self.rx.close();
        while let Ok(req) = self.rx.try_recv() {
            let _ = self.events.send(json!({
                "type":"input_delivery","id":req.id,"turn_id":self.turn_id,"delivered":false
            }));
        }
    }
}

impl Drop for Steering {
    fn drop(&mut self) {
        self.reject_unsent();
        for wire in self.pending.keys().cloned().collect::<Vec<_>>() {
            self.receipt(&wire, false);
        }
    }
}

pub(crate) fn uuid() -> Result<String, String> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|error| error.to_string())?;
    bytes[6] = (bytes[6] & 15) | 64;
    bytes[8] = (bytes[8] & 63) | 128;
    let s = format!("{:032x}", u128::from_be_bytes(bytes));
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &s[..8],
        &s[8..12],
        &s[12..16],
        &s[16..20],
        &s[20..]
    ))
}

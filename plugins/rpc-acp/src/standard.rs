mod decisions;
mod history;
mod live;
mod prompt;
mod sessions;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use nacho_contracts::decision::DecisionRecord;
use nacho_contracts::protocol::RpcError;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

use crate::{DOWNSTREAM_ERROR, INVALID_PARAMS, METHOD_NOT_FOUND, RpcAcpPlugin, VERSION};

type Result<T> = std::result::Result<T, RpcError>;

pub struct AcpConnection {
    rpc: Arc<RpcAcpPlugin>,
    state: Mutex<State>,
    outgoing: mpsc::Sender<String>,
}

#[derive(Default)]
struct State {
    capabilities: Option<Value>,
    input_closed: bool,
    active: HashMap<String, Active>,
    cursor: HashMap<String, u64>,
    pending: HashMap<String, DecisionRecord>,
    serial: u64,
}

struct Active {
    draft: live::Draft,
    answered: std::collections::HashSet<String>,
    generation: u64,
    id: Value,
    cancel: Option<oneshot::Sender<()>>,
}

impl AcpConnection {
    pub fn new(rpc: Arc<RpcAcpPlugin>, outgoing: mpsc::Sender<String>) -> Arc<Self> {
        Arc::new(Self {
            rpc,
            state: Mutex::default(),
            outgoing,
        })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    pub fn negotiated(&self) -> bool {
        self.state().capabilities.is_some()
    }

    pub fn negotiate(&self, message: &Value) -> bool {
        if message["method"] == "initialize" && message["params"]["protocolVersion"].is_u64() {
            self.state().capabilities = Some(message["params"]["clientCapabilities"].clone());
        }
        self.negotiated()
    }

    pub fn input_closed(&self) {
        let mut state = self.state();
        state.input_closed = true;
        let State {
            active, pending, ..
        } = &mut *state;
        for record in pending.values() {
            if let Some(signal) = active
                .get_mut(&record.request.session_id)
                .and_then(|a| a.cancel.take())
            {
                let _ = signal.send(());
            }
        }
    }

    pub fn accept(self: &Arc<Self>, message: Value) -> impl Future<Output = ()> + Send + 'static {
        let prompt = match message["method"].as_str() {
            Some("session/prompt") if message.get("id").is_some() => Some(self.register(&message)),
            Some("session/cancel" | "$/cancel_request") => {
                self.cancel(&message["params"]);
                None
            }
            _ => None,
        };
        let is_answer = message.get("method").is_none()
            && (message.get("result").is_some() || message.get("error").is_some());
        let answer = is_answer.then(|| self.claim(&message["id"])).flatten();
        let connection = self.clone();
        async move {
            if is_answer {
                if let Some((record, generation)) = answer {
                    connection.answer(&message, record, generation).await;
                }
                return;
            }
            let Some(id) = message.get("id") else {
                return;
            };
            let result = match prompt {
                Some(Ok(signal)) => connection.prompt(&message["params"], signal).await,
                Some(Err(err)) => Err(err),
                None => connection.dispatch(&message).await,
            };
            let body = match result {
                Ok(value) => json!({"jsonrpc":"2.0","id":id,"result":value}),
                Err(error) => json!({"jsonrpc":"2.0","id":id,"error":error}),
            };
            let _ = connection.send(body).await;
        }
    }

    fn register(&self, message: &Value) -> Result<oneshot::Receiver<()>> {
        let session = string(&message["params"], "sessionId")?;
        let mut state = self.state();
        if state.active.contains_key(session) {
            return Err(failed("Session already has an active prompt"));
        }
        let (tx, rx) = oneshot::channel();
        state.serial += 1;
        let generation = state.serial;
        state.active.insert(
            session.to_owned(),
            Active {
                draft: live::Draft::default(),
                answered: Default::default(),
                generation,
                id: message["id"].clone(),
                cancel: Some(tx),
            },
        );
        Ok(rx)
    }

    fn cancel(&self, params: &Value) {
        let mut state = self.state();
        let target = match params["sessionId"].as_str() {
            Some(id) => state.active.get_mut(id),
            None => state
                .active
                .values_mut()
                .find(|a| Some(&a.id) == params.get("requestId")),
        };
        if let Some(signal) = target.and_then(|a| a.cancel.take()) {
            let _ = signal.send(());
        }
    }

    async fn dispatch(&self, message: &Value) -> Result<Value> {
        let p = &message["params"];
        match message["method"].as_str() {
            Some("initialize") => {
                self.rpc.mounted().map_err(crate::downstream)?;
                Ok(
                    json!({"protocolVersion":1,"agentInfo":{"name":"nacho","version":VERSION},
                    "agentCapabilities":{"loadSession":true,"sessionCapabilities":{"list":{},"resume":{}},
                        "promptCapabilities":{"image":true,"audio":true,"embeddedContext":true}}}),
                )
            }
            Some("session/new") => self.new_session(p).await,
            Some("session/list") => self.list_sessions(p).await,
            Some("session/load" | "session/resume") => {
                self.open_session(p, message["method"] == "session/load")
                    .await
            }
            Some("session/cancel" | "$/cancel_request") => Ok(Value::Null),
            Some(method) => Err(RpcError {
                code: METHOD_NOT_FOUND,
                message: format!("method not found: {method}"),
            }),
            None => Err(RpcError {
                code: -32600,
                message: "Invalid request".into(),
            }),
        }
    }

    async fn send(&self, message: Value) -> Result<()> {
        self.outgoing
            .send(message.to_string())
            .await
            .map_err(|_| failed("Disconnected"))
    }
}

fn string<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value[key]
        .as_str()
        .ok_or_else(|| invalid(&format!("Expected a string for {key}")))
}

fn invalid(message: &str) -> RpcError {
    RpcError {
        code: INVALID_PARAMS,
        message: message.to_owned(),
    }
}

fn failed(message: &str) -> RpcError {
    RpcError {
        code: DOWNSTREAM_ERROR,
        message: message.to_owned(),
    }
}

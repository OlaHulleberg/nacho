use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use futures_channel::mpsc::{self, UnboundedReceiver, UnboundedSender};
use nacho_contracts::{services, topics};
use nacho_kernel::{BoxFuture, Context, Kernel, KernelError, Manifest, Payload, PluginInstance};
use serde_json::{Value, json};

const PLUGIN_ID: &str = "nacho.cf.stream-bridge";
const VERSION: &str = "0.1.0";

pub type SseChunk = Result<Vec<u8>, worker::Error>;
type SinkEntry = (u64, String, UnboundedSender<SseChunk>);

#[derive(Clone, Default)]
pub struct StreamHub {
    next_id: Arc<Mutex<u64>>,
    sinks: Arc<Mutex<Vec<SinkEntry>>>,
    active_turns: Arc<Mutex<BTreeMap<String, usize>>>,
}

pub struct ActiveTurnGuard {
    active_turns: Arc<Mutex<BTreeMap<String, usize>>>,
    session_id: String,
}

impl Drop for ActiveTurnGuard {
    fn drop(&mut self) {
        let mut guard = self
            .active_turns
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(count) = guard.get_mut(&self.session_id) {
            if *count <= 1 {
                guard.remove(&self.session_id);
            } else {
                *count -= 1;
            }
        }
    }
}

impl StreamHub {
    pub fn begin_turn(&self, session_id: &str) -> ActiveTurnGuard {
        let mut guard = self
            .active_turns
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard.entry(session_id.to_owned()).or_insert(0) += 1;
        ActiveTurnGuard {
            active_turns: self.active_turns.clone(),
            session_id: session_id.to_owned(),
        }
    }

    pub fn is_turn_active(&self, session_id: &str) -> bool {
        self.active_turns
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(session_id)
            .is_some_and(|&count| count > 0)
    }
    pub fn open(&self, session_id: &str) -> (u64, UnboundedSender<SseChunk>, UnboundedReceiver<SseChunk>) {
        let (tx, rx) = mpsc::unbounded();
        let id = {
            let mut next = self
                .next_id
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *next += 1;
            *next
        };
        self.sinks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push((id, session_id.to_owned(), tx.clone()));
        (id, tx, rx)
    }

    pub fn close(&self, id: u64) {
        self.sinks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|(entry_id, _, _)| *entry_id != id);
    }

    pub fn broadcast(&self, session_id: &str, frame: &Value) {
        let bytes = sse_frame(frame);
        let mut sinks = self
            .sinks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        sinks.retain(|(_, target, tx)| {
            if target != session_id {
                return true;
            }
            tx.unbounded_send(Ok(bytes.clone())).is_ok()
        });
    }

    pub fn broadcast_all(&self, frame: &Value) {
        let bytes = sse_frame(frame);
        let mut sinks = self
            .sinks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        sinks.retain(|(_, _, tx)| tx.unbounded_send(Ok(bytes.clone())).is_ok());
    }

    pub fn is_root_session(&self, session_id: &str) -> bool {
        let sinks = self
            .sinks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        sinks.iter().any(|(_, target, _)| target == session_id)
    }
}

pub fn sse_frame(value: &Value) -> Vec<u8> {
    format!("data: {value}\n\n").into_bytes()
}

pub struct CfStreamBridgePlugin {
    kernel: Kernel,
    hub: StreamHub,
}

impl CfStreamBridgePlugin {
    pub fn new(kernel: Kernel, hub: StreamHub) -> Self {
        Self { kernel, hub }
    }
}

impl PluginInstance for CfStreamBridgePlugin {
    fn describe(&self) -> Manifest {
        Manifest {
            id: PLUGIN_ID.to_owned(),
            version: VERSION.to_owned(),
            provides: vec![services::KERNEL_CONTROL.to_owned()],
            requires: Vec::new(),
        }
    }

    fn mount<'a>(
        &'a self,
        ctx: Context,
        _config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            ctx.provide_service(services::KERNEL_CONTROL)?;
            ctx.subscribe(topics::AGENT_DELTA)?;
            ctx.subscribe(topics::SESSION_EVENT)?;
            ctx.subscribe(topics::EXEC_OUTPUT)?;
            Ok(())
        })
    }

    fn invoke_service<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        _input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move {
            if service != services::KERNEL_CONTROL {
                return Err(KernelError::ServiceNotFound(service.to_owned()));
            }
            match method {
                "status" => Payload::json(&self.kernel.status()),
                other => Err(KernelError::plugin(
                    "unknown_method",
                    format!("unsupported method kernel_control.{other}"),
                )),
            }
        })
    }

    fn on_event<'a>(
        &'a self,
        topic: &'a str,
        payload: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            let Ok(value) = payload.parse_json::<Value>() else {
                return Ok(());
            };
            let Some(session_id) = value.get("session_id").and_then(Value::as_str) else {
                return Ok(());
            };
            if topic == topics::AGENT_DELTA {
                if let Some(delta) = value.get("delta").and_then(Value::as_str) {
                    self.hub.broadcast_all(&json!({
                        "type": "delta",
                        "session_id": session_id,
                        "delta": delta
                    }));
                }
            } else if topic == topics::EXEC_OUTPUT {
                if let Some(chunk) = value.get("chunk").and_then(Value::as_str) {
                    self.hub.broadcast_all(&json!({
                        "type": "exec_output",
                        "session_id": session_id,
                        "stream": value.get("stream").and_then(Value::as_str).unwrap_or("stdout"),
                        "chunk": chunk,
                        "backend": value.get("backend").cloned().unwrap_or(Value::Null),
                    }));
                }
            } else if topic == topics::SESSION_EVENT {
                let kind = value.get("kind").and_then(Value::as_str);
                let skip_root_user = kind == Some("user_message") && self.hub.is_root_session(session_id);
                if !skip_root_user {
                    self.hub
                        .broadcast_all(&json!({ "type": "event", "event": value }));
                }
            }
            Ok(())
        })
    }
}

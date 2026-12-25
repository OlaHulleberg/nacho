use super::{ExecChunk, StreamHub};
use nacho_contracts::{services, topics};
use nacho_kernel::{BoxFuture, Context, Kernel, KernelError, Manifest, Payload, PluginInstance};
use serde_json::{Value, json};

const PLUGIN_ID: &str = "nacho.cf.stream-bridge";
const VERSION: &str = "0.1.0";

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
            provides: Vec::new(),
            requires: Vec::new(),
        }
    }

    fn mount<'a>(
        &'a self,
        ctx: Context,
        _config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            ctx.subscribe(topics::AGENT_DELTA)?;
            ctx.subscribe(topics::SESSION_EVENT)?;
            ctx.subscribe(topics::USAGE_RECORDED)?;
            ctx.subscribe(topics::EXEC_OUTPUT)?;
            Ok(())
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
                if value["replace"] == true
                    && let Some(text) = value["text"].as_str()
                {
                    self.hub.broadcast_text(session_id, text, true);
                } else if let Some(delta) = value.get("delta").and_then(Value::as_str) {
                    self.hub.broadcast_delta(session_id, delta);
                }
            } else if topic == topics::EXEC_OUTPUT {
                if let Some(chunk) = value["chunk"].as_str() {
                    self.hub.broadcast_exec(
                        session_id,
                        ExecChunk {
                            call_id: value["call_id"].as_str(),
                            stream: value["stream"].as_str().unwrap_or("stdout"),
                            chunk,
                            backend: value["backend"].as_str(),
                        },
                    );
                }
            } else if topic == topics::SESSION_EVENT {
                self.hub.broadcast_event(session_id, &value);
            } else if topic == topics::USAGE_RECORDED {
                let record: nacho_contracts::usage::UsageRecord = payload.parse_json()?;
                let event = nacho_contracts::session::AppendEventReq {
                    session_id: record.session_id.clone(),
                    kind: "usage_recorded".to_owned(),
                    payload: json!(record),
                };
                self.kernel
                    .call_service(services::SESSION, "append_event", Payload::json(&event)?)
                    .await?;
            }
            Ok(())
        })
    }
}

use nacho_contracts::acp_remote::{AcpProxyTurnReq, AcpSteering};
use nacho_contracts::agent::ExternalSteerReq;
use serde_json::{Value, json};

use super::{AttemptErr, TurnIo, send_rpc};
use crate::state::ProxyState;
use crate::steering::Steering;

pub(super) struct PromptSteering {
    pub inbox: Steering,
    mode: AcpSteering,
    pending: Option<Handoff>,
}

struct Handoff {
    rpc_id: u64,
    input_id: String,
    early_reply: Option<Value>,
}

impl PromptSteering {
    pub async fn open(
        state: &ProxyState,
        req: &AcpProxyTurnReq,
        tx: &crate::turn::Events,
        advertised: bool,
    ) -> Self {
        let mode = req.harness.launch.acp_steering;
        let supported = advertised || mode == AcpSteering::SupersedingPrompt;
        Self {
            inbox: Steering::open(state, req, tx, supported).await,
            mode,
            pending: None,
        }
    }

    pub fn awaiting_handoff(&self) -> bool {
        self.pending.is_some()
    }

    pub async fn send(
        &mut self,
        io: &mut TurnIo<'_>,
        session: &str,
        input: ExternalSteerReq,
    ) -> Result<(), AttemptErr> {
        let mut prompt = Vec::new();
        for img in &input.images {
            prompt.push(json!({"type":"image","mimeType":img.mime_type,"data":img.data_base64}));
        }
        prompt.push(json!({"type":"text","text":input.prompt}));
        let mut params = json!({"sessionId":session, "prompt":prompt});
        let id = io.proc.next_id();
        let method = match self.mode {
            AcpSteering::Advertised => {
                params["_meta"] = json!({"steering":{"idleBehavior":"promptRequired"}});
                self.inbox.track(&input, input.id.clone(), Some(id));
                "_session/steering"
            }
            AcpSteering::SupersedingPrompt => {
                self.pending = Some(Handoff {
                    rpc_id: id,
                    input_id: input.id,
                    early_reply: None,
                });
                "session/prompt"
            }
        };
        send_rpc(&mut io.proc.stdin, id, method, params)
            .await
            .map_err(AttemptErr::Final)
    }

    pub fn terminal_reply(&mut self, active: &mut u64, frame: Value) -> Option<Value> {
        let id = frame["id"].as_u64()?;
        if let Some(next) = &mut self.pending
            && id == next.rpc_id
        {
            if frame.get("error").is_some() {
                self.inbox.delivery(&next.input_id, false);
                self.pending = None;
            } else {
                next.early_reply = Some(frame);
            }
            return None;
        }
        if id != *active {
            return None;
        }
        let result = &frame["result"];
        if result["stopReason"] == "end_turn"
            && result["usage"].is_null()
            && let Some(next) = self.pending.take()
        {
            self.inbox.delivery(&next.input_id, true);
            *active = next.rpc_id;
            return next.early_reply;
        }
        Some(frame)
    }
}

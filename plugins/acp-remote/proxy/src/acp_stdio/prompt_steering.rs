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
    prior_reply: Option<Value>,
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

    pub fn active_id(&self, active: u64) -> u64 {
        self.pending
            .as_ref()
            .filter(|next| next.prior_reply.is_some())
            .map_or(active, |next| next.rpc_id)
    }

    pub fn prior_reply(&self) -> Option<Value> {
        self.pending
            .as_ref()
            .and_then(|next| next.prior_reply.clone())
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
        if !input.prompt.is_empty() || prompt.is_empty() {
            prompt.push(json!({"type":"text","text":input.prompt}));
        }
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
                    prior_reply: None,
                });
                "session/prompt"
            }
        };
        send_rpc(&mut io.proc.stdin, id, method, params)
            .await
            .map_err(AttemptErr::Final)
    }

    pub fn observe_progress(&mut self, active: &mut u64, frame: &Value) {
        if self
            .pending
            .as_ref()
            .is_none_or(|next| next.prior_reply.is_none())
            || !is_turn_progress(frame)
        {
            return;
        }
        if let Some(next) = self.pending.take() {
            self.inbox.delivery(&next.input_id, true);
            *active = next.rpc_id;
        }
    }

    pub fn terminal_reply(&mut self, active: &mut u64, frame: Value) -> Option<Value> {
        let id = frame["id"].as_u64()?;
        if self.pending.as_ref().is_some_and(|next| id == next.rpc_id) {
            return self.handle_next_reply(active, frame);
        }
        if id != *active {
            return None;
        }
        self.handle_active_reply(active, frame)
    }

    fn handle_next_reply(&mut self, active: &mut u64, frame: Value) -> Option<Value> {
        if frame.get("error").is_some() {
            let next = self.pending.take()?;
            self.inbox.delivery(&next.input_id, false);
            return next.prior_reply;
        }
        if self
            .pending
            .as_ref()
            .is_some_and(|next| next.prior_reply.is_some())
        {
            let next = self.pending.take()?;
            self.inbox.delivery(&next.input_id, true);
            *active = next.rpc_id;
            return Some(frame);
        }
        if let Some(next) = &mut self.pending {
            next.early_reply = Some(frame);
        }
        None
    }

    fn handle_active_reply(&mut self, active: &mut u64, frame: Value) -> Option<Value> {
        let result = &frame["result"];
        if !is_clean_end(&frame, result) || self.pending.is_none() {
            return Some(frame);
        }
        let immediate = result["usage"].is_null()
            || self
                .pending
                .as_ref()
                .is_some_and(|next| next.early_reply.is_some());
        if immediate && let Some(next) = self.pending.take() {
            self.inbox.delivery(&next.input_id, true);
            *active = next.rpc_id;
            return next.early_reply;
        }
        if let Some(next) = &mut self.pending {
            next.prior_reply = Some(frame);
        }
        None
    }
}

fn is_clean_end(frame: &Value, result: &Value) -> bool {
    frame.get("error").is_none()
        && matches!(
            result["stopReason"].as_str(),
            Some("end_turn" | "stop" | "completed" | "stop_sequence")
        )
}

fn is_turn_progress(frame: &Value) -> bool {
    match frame["method"].as_str() {
        Some(
            "session/request_permission" | "elicitation/create" | "opencode/session/child_update",
        ) => true,
        Some("session/update") => matches!(
            frame["params"]["update"]["sessionUpdate"].as_str(),
            Some(
                "agent_message_chunk"
                    | "agent_thought_chunk"
                    | "user_message_chunk"
                    | "tool_call"
                    | "tool_call_update"
                    | "plan"
                    | "plan_update"
                    | "plan_removed"
                    | "subagent_update"
                    | "session_message"
                    | "session_message_chunk"
                    | "compaction_update"
                    | "compaction_summary_chunk"
            )
        ),
        _ => false,
    }
}

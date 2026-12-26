use super::*;
use nacho_contracts::agent::{FollowUpApplyReq, FollowUpApplyRes, FollowUpMode, FollowUpOp};
use nacho_durable_loop::followups::Target;
use turns::TurnHost;

impl NachoSessionDo {
    pub(super) async fn fast_followups(
        &self,
        root: &str,
        path: &str,
        req: &mut Request,
    ) -> Result<Response, KernelError> {
        let sql = self.turns.sql();
        self.ensure_fast_tables(&sql)?;
        let input = body_payload(req).await?;
        #[derive(serde::Deserialize)]
        struct RequestBody {
            session_id: String,
            op: Option<FollowUpOp>,
        }
        let RequestBody { session_id, op } = input.parse_json()?;
        let sid = &session_id;
        let read = path.ends_with("followups_read");
        if sid != root && !fast_sql::is_descendant_subagent(&sql, root, sid)? {
            let kernel = self.kernel().await?;
            let method = if read {
                "followups_read"
            } else {
                "followups_apply"
            };
            return payload_response(kernel.call_service(services::LOOP, method, input).await?);
        }
        if read {
            let list = self.turns.queue.list(sid)?;
            if self.kernel.get().is_none() && !list.items.is_empty() {
                self.kick(sid);
            }
            return json_response(&list, 200);
        }
        let body = FollowUpApplyReq {
            session_id: session_id.clone(),
            op: op
                .ok_or_else(|| KernelError::plugin("invalid_request", "Missing queue operation"))?,
        };
        let result = match self.turns.enqueue(body) {
            Err(KernelError::Plugin { code, message }) if code == "already_sent" => {
                return json_response(
                    &json!({"error":code,"message":message,"already_dispatched":true}),
                    409,
                );
            }
            result => result?,
        };
        if result.started {
            self.kick(sid);
        }
        json_response(&result, 200)
    }

    fn kick(&self, sid: &str) {
        if let Some(kernel) = self.kernel.get() {
            self.turns
                .start_followup_turn(kernel.clone(), sid.to_owned());
        } else {
            let owner = self.clone();
            self.state.wait_until(async move {
                if let Err(err) = owner.kernel().await {
                    tracing::error!("queue recovery failed: {err}")
                }
            });
        }
    }
}

impl TurnHost {
    pub(super) fn ready(&self, sid: &str) -> bool {
        if self.hub.is_root_session(sid)
            || !self.queue.runnable(sid).unwrap_or(false)
            || turns::is_recovering_status(&self.sql(), sid)
        {
            return false;
        }
        self.queue.checkpoint(sid).is_ok_and(|cp| {
            cp["phase"].is_string()
                && (cp["phase"] != "pending_approval" || self.interrupt_pending(sid))
        })
    }

    fn interrupt_pending(&self, sid: &str) -> bool {
        self.queue.state(sid).is_ok_and(|s| {
            s.items
                .first()
                .is_some_and(|i| i.mode == FollowUpMode::Interrupt)
        })
    }

    pub(super) fn settle_queue(&self, sid: &str) -> Result<(), KernelError> {
        if turns::is_recovering_status(&self.sql(), sid) {
            return Ok(());
        }
        let mut state = self.queue.state(sid)?;
        if state.settle_turn(u64::MAX) {
            state.rev += 1;
            self.queue.write(sid, state)?;
        }
        Ok(())
    }

    pub(super) fn recover_queues(&self, kernel: &Kernel) -> Result<(), KernelError> {
        for sid in self.queue.pending()? {
            self.settle_queue(&sid)?;
            if self.ready(&sid) {
                self.start_followup_turn(kernel.clone(), sid);
            }
        }
        Ok(())
    }

    pub(super) fn start_followup_turn(&self, kernel: Kernel, sid: String) {
        let host = self.clone();
        self.wait_until(async move {
            if host.ready(&sid)
                && let Ok(payload) = Payload::json(&json!({"session_id":sid}))
            {
                let _ = host
                    .run_logical_turn(&kernel, &sid, "run_followups", payload)
                    .await;
            }
        });
    }

    pub(super) fn queue_busy(&self, req: RunTurnReq) -> Result<Response, KernelError> {
        let result = self.enqueue(FollowUpApplyReq {
            session_id: req.session_id,
            op: FollowUpOp::Add {
                id: None,
                mode: FollowUpMode::Steer,
                content: req.prompt,
                images: req.images,
                audio: req.audio,
                attachments: req.attachments,
            },
        })?;
        json_response(&json!({"queued":true,"followups":result}), 202)
    }

    fn enqueue(&self, req: FollowUpApplyReq) -> Result<FollowUpApplyRes, KernelError> {
        let sid = &req.session_id;
        let mut state = self.queue.state(sid)?;
        let mode = match &req.op {
            FollowUpOp::Add { mode, .. } | FollowUpOp::SetMode { mode, .. } => Some(*mode),
            _ => None,
        };
        let active = self.hub.is_root_session(sid);
        let target = if active && mode == Some(FollowUpMode::Steer) {
            external(&self.queue.checkpoint(sid)?)
        } else {
            Target::Other
        };
        let mut res = state
            .apply(sid, req.op, &target)
            .map_err(|e| KernelError::plugin(e.code, e.message))?;
        if res.rev == state.rev {
            return Ok(res);
        }
        state.rev = res.rev;
        self.queue.write(sid, state)?;
        if !active {
            res.started = self.ready(sid);
        } else if mode == Some(FollowUpMode::Interrupt) {
            let host = self.clone();
            let id = sid.to_owned();
            self.wait_until(async move {
                if host.hub.is_root_session(&id) && host.interrupt_pending(&id) {
                    let _ = host.engine.interrupt(&id).await;
                }
            });
        } else if matches!(target, Target::External { .. }) {
            let engine = self.engine.clone();
            let dispatch = res.clone();
            self.wait_until(async move {
                let _ = engine.dispatch_external(target, dispatch).await;
            });
        }
        Ok(res)
    }
}

fn external(cp: &Value) -> Target {
    if cp["phase"] == "pending_external"
        && let Some(service) = cp["service"].as_str()
        && let Some(turn_id) = cp["turn_id"].as_u64()
    {
        Target::External {
            service: service.into(),
            turn_id,
            vision: cp["vision"] != 0,
        }
    } else {
        Target::Waiting
    }
}

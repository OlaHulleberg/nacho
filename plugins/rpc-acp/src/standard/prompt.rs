use super::{AcpConnection, Result, failed, invalid, string};
use nacho_contracts::protocol::RpcNotification;
use nacho_contracts::{services, topics};
use serde_json::{Value, json};
use tokio::sync::{broadcast::error::RecvError, oneshot};

impl AcpConnection {
    pub(super) async fn prompt(
        &self,
        params: &Value,
        signal: oneshot::Receiver<()>,
    ) -> Result<Value> {
        let session = string(params, "sessionId")?;
        let result = self.prompt_turn(session, params, signal).await;
        let retired = self.retire(session, &Default::default()).await;
        self.state().active.remove(session);
        retired?;
        result
    }

    async fn prompt_turn(
        &self,
        session: &str,
        params: &Value,
        mut signal: oneshot::Receiver<()>,
    ) -> Result<Value> {
        let input = blocks(session, &params["prompt"])?;
        self.require_session(session).await?;
        let mut cursor = self.initial_cursor(session).await?;
        let mut events = self.rpc.subscribe_notifications();
        let mut suspended = None;
        let mut cancelled = signal.try_recv().is_ok();
        if cancelled {
            return Ok(json!({"stopReason":"cancelled"}));
        }
        let run = self.rpc.session_prompt(input);
        tokio::pin!(run);
        let end = loop {
            let terminal = tokio::select! {
                biased;
                _ = &mut signal, if !cancelled => {
                    cancelled = true;
                    self.cancel_turn(session).await?;
                    suspended.is_some().then_some(Value::Null)
                }
                result = &mut run, if suspended.is_none() => {
                    let Ok(turn) = result else { break result };
                    if cancelled || turn["phase"]["phase"] != "pending_approval" {
                        break Ok(turn);
                    }
                    suspended = Some(turn["turn_id"].clone());
                    self.reconcile_prompt(session, suspended.as_ref()).await?
                }
                event = events.recv() => {
                    self.notice(session, &mut cursor, event, suspended.as_ref()).await?
                }
            };
            if let Some(turn) = terminal {
                break Ok(turn);
            }
        };
        let last = self.history(session, cursor, false).await?;
        self.state().cursor.insert(session.to_owned(), last);
        if cancelled {
            return Ok(json!({"stopReason":"cancelled"}));
        }
        outcome(&end?)
    }

    async fn cancel_turn(&self, session: &str) -> Result<()> {
        self.rpc
            .call(services::LOOP, "cancel_turn", json!({"session_id":session}))
            .await?;
        Ok(())
    }

    async fn notice(
        &self,
        session: &str,
        cursor: &mut u64,
        event: std::result::Result<RpcNotification, RecvError>,
        suspended: Option<&Value>,
    ) -> Result<Option<Value>> {
        let notification = match event {
            Ok(msg) => msg,
            Err(RecvError::Lagged(_)) => {
                self.lagged(session);
                *cursor = self.history(session, *cursor, false).await?;
                return self.reconcile_prompt(session, suspended).await;
            }
            Err(RecvError::Closed) => return Err(failed("Session notifications closed")),
        };
        let data = &notification.params["data"];
        let topic = notification.params["topic"].as_str().unwrap_or_default();
        if topic == topics::DECISIONS_UPDATED && data["root_session_id"] == session {
            self.decisions(session, suspended.is_some()).await?;
        }
        if data["session_id"] != session {
            return Ok(None);
        }
        if topic == topics::AGENT_DELTA {
            self.delta(session, data).await?;
        }
        if Some(&data["turn_id"]) == suspended {
            match topic {
                topics::AGENT_DONE => return Ok(Some(data.clone())),
                topics::AGENT_CANCELLED => {
                    return Ok(Some(json!({"stop":{"reason":"cancelled"}})));
                }
                _ => {}
            }
        }
        if topic == topics::SESSION_EVENT
            && let Some(seq) = data["seq"].as_u64().filter(|n| *n > *cursor)
        {
            if seq > *cursor + 1 {
                self.lagged(session);
                *cursor = self.history(session, *cursor, false).await?;
            } else {
                self.publish(session, data, false).await?;
                *cursor = seq;
            }
            if data["kind"] == "tool_pending" && suspended.is_some() {
                self.decisions(session, true).await?;
            }
        }
        Ok(None)
    }

    async fn reconcile_prompt(
        &self,
        session: &str,
        suspended: Option<&Value>,
    ) -> Result<Option<Value>> {
        let terminal = self.terminal_checkpoint(session, suspended).await?;
        if terminal.is_none() {
            self.decisions(session, suspended.is_some()).await?;
        }
        Ok(terminal)
    }

    async fn terminal_checkpoint(
        &self,
        session: &str,
        suspended: Option<&Value>,
    ) -> Result<Option<Value>> {
        let Some(id) = suspended else {
            return Ok(None);
        };
        let mut saved = self
            .rpc
            .call(
                services::SESSION,
                "get_checkpoint",
                json!({"session_id":session}),
            )
            .await?;
        let checkpoint = saved["checkpoint"].take();
        let terminal = matches!(
            checkpoint["phase"]["phase"].as_str(),
            Some("completed" | "failed")
        );
        Ok((terminal && &checkpoint["turn_id"] == id).then_some(checkpoint))
    }
}

fn outcome(turn: &Value) -> Result<Value> {
    let error = turn["phase"]["error"]
        .as_str()
        .or_else(|| turn["error"].as_str());
    let reason = turn["stop"]["reason"].as_str();
    let stop = match reason {
        Some(
            value @ ("max_tokens" | "max_turn_requests" | "cancelled" | "refusal" | "end_turn"),
        ) => value,
        _ if error == Some("max steps exceeded") => "max_turn_requests",
        None if error.is_none()
            && (turn["phase"]["phase"] == "completed"
                || (turn["phase"].is_null() && turn["answer"].is_string())) =>
        {
            "end_turn"
        }
        _ => {
            return Err(failed(
                error
                    .or_else(|| turn["stop"]["message"].as_str())
                    .unwrap_or("Turn did not complete"),
            ));
        }
    };
    Ok(json!({"stopReason":stop}))
}

fn blocks(session: &str, prompt: &Value) -> Result<Value> {
    let blocks = prompt
        .as_array()
        .ok_or_else(|| invalid("Expected prompt content blocks"))?;
    let mut text = String::new();
    let mut images = Vec::new();
    let mut audio = Vec::new();
    for (i, block) in blocks.iter().enumerate() {
        match string(block, "type")? {
            "text" => text.push_str(string(block, "text")?),
            "resource_link" => text.push_str(&format!(
                "\n{}: {}\n",
                string(block, "name")?,
                string(block, "uri")?
            )),
            "resource" => {
                let resource = &block["resource"];
                let body = resource["text"]
                    .as_str()
                    .or_else(|| resource["blob"].as_str())
                    .ok_or_else(|| invalid("Expected resource text or blob"))?;
                text.push_str(&format!("\n{}:\n{body}\n", string(resource, "uri")?));
            }
            kind @ ("image" | "audio") => {
                let data = string(block, "data")?;
                let size = (data.trim_end_matches('=').len() * 3) / 4;
                let name = format!("{kind}-{i}");
                let media = json!({"name":name,"id":name,"mime_type":string(block,"mimeType")?,
                    "size_bytes":size,"data_base64":data});
                if kind == "audio" {
                    audio.push(media);
                } else {
                    images.push(media);
                }
            }
            _ => return Err(invalid("Unsupported prompt content block")),
        }
    }
    Ok(json!({"session_id":session,"prompt":text,"images":images,"audio":audio}))
}

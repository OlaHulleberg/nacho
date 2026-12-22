use super::*;
use crate::attachments;
use nacho_contracts::agent::{ExternalSteerReq, InputDelivery, PreModelMessage};
use nacho_contracts::llm::ChatMessage;
use nacho_contracts::topics;
use serde_json::json;

pub(super) enum Target {
    Other,
    Queue,
    Local,
    External {
        service: String,
        turn_id: u64,
        vision: bool,
    },
}

pub(super) async fn target(host: &impl Host, req: &FollowUpApplyReq) -> Result<Target, HostError> {
    if !matches!(
        req.op,
        FollowUpOp::Add {
            mode: FollowUpMode::Steer,
            ..
        } | FollowUpOp::SetMode {
            mode: FollowUpMode::Steer,
            ..
        }
    ) {
        return Ok(Target::Other);
    }
    let sid = &req.session_id;
    if !store::status(host, sid).await?.running || store::is_cancelled(host, sid).await {
        return Ok(Target::Queue);
    }
    let Some(cp) = store::load(host, sid).await? else {
        return Ok(Target::Queue);
    };
    Ok(match cp.phase {
        LoopPhase::PendingExternal { service } => Target::External {
            service,
            turn_id: cp.turn_id,
            vision: cp.supports_vision.unwrap_or(true),
        },
        LoopPhase::PendingModel | LoopPhase::PendingExec { .. } => Target::Local,
        _ => Target::Queue,
    })
}

impl Target {
    pub(super) fn reserve(&self, state: &mut StoredState, id: &str) -> Result<(), HostError> {
        match self {
            Self::Queue => find_mut(state, id)?.mode = FollowUpMode::Queue,
            Self::External { turn_id, .. } => {
                state.in_flight.insert(id.to_owned(), *turn_id);
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) async fn dispatch(
        &self,
        host: &impl Host,
        result: FollowUpApplyRes,
    ) -> Result<FollowUpApplyRes, HostError> {
        let Self::External {
            service,
            turn_id,
            vision,
        } = self
        else {
            return Ok(result);
        };
        let sid = &result.session_id;
        let id = result.item_id.as_deref().ok_or_else(conflict)?;
        let item = result
            .items
            .iter()
            .find(|it| it.id == id)
            .ok_or_else(conflict)?;
        let mut images = item.images.clone();
        let suffix = attachments::resolve(host, sid, &item.attachments, *vision, &mut images).await;
        let mut prompt = attachments::append_attachment_suffix(&item.content, &suffix);
        if !vision && !images.is_empty() {
            prompt = crate::hooks::text_without_images(&prompt, images.len());
            images.clear();
        }
        let input = ExternalSteerReq {
            session_id: sid.clone(),
            turn_id: *turn_id,
            id: id.to_owned(),
            prompt,
            images,
        };
        let outcome = host
            .call(service, "steer_external_turn", encode(&input)?)
            .await;
        let rejected = match outcome {
            Ok(value) => value["accepted"] == false,
            Err(err) => matches!(
                err.code.as_str(),
                "unknown" | "unknown_method" | "service_not_found"
            ),
        };
        if rejected {
            receive(
                host,
                InputDelivery {
                    session_id: sid.clone(),
                    turn_id: *turn_id,
                    id: id.to_owned(),
                    delivered: false,
                },
            )
            .await?;
        }
        let current = load(host, sid).await?;
        Ok(response(sid, &current.state, result.item_id))
    }
}

async fn notify(host: &impl Host, sid: &str) {
    let _ = host
        .emit(
            topics::UI_UPDATED,
            json!({"action":"followups","session_id":sid}),
        )
        .await;
}

pub(crate) async fn receive(host: &impl Host, receipt: InputDelivery) -> Result<(), HostError> {
    let sid = &receipt.session_id;
    for _ in 0..MAX_ATTEMPTS {
        let mut snapshot = load(host, sid).await?;
        let state = &mut snapshot.state;
        if state.in_flight.remove(&receipt.id) != Some(receipt.turn_id) {
            return Ok(());
        }
        let index = find_index(state, &receipt.id)?;
        let mut item = state.items.remove(index);
        if receipt.delivered {
            state.recorded.push((receipt.turn_id, item.clone()));
        } else {
            item.mode = FollowUpMode::Queue;
            state.items.insert(index, item.clone());
        }
        if !commit(host, sid, snapshot).await? {
            continue;
        }
        if receipt.delivered {
            let mut payload =
                attachments::user_payload(&item.content, &item.images, &item.attachments);
            payload["steer_id"] = json!(item.id);
            payload["turn_id"] = json!(receipt.turn_id);
            store::append(host, sid, "user_message", payload).await?;
        }
        notify(host, sid).await;
        return Ok(());
    }
    Err(conflict())
}

pub(crate) async fn finish(host: &impl Host, cp: &mut LoopCheckpoint) -> Result<(), HostError> {
    let sid = &cp.session_id;
    for _ in 0..MAX_ATTEMPTS {
        let mut snapshot = load(host, sid).await?;
        let state = &mut snapshot.state;
        if state.in_flight.is_empty() && state.recorded.is_empty() {
            return Ok(());
        }
        for item in &mut state.items {
            if state.in_flight.get(&item.id) == Some(&cp.turn_id) {
                state.in_flight.remove(&item.id);
                item.mode = FollowUpMode::Hold;
            }
        }
        let mut messages = Vec::new();
        state.recorded.retain(|(turn, item)| {
            if *turn != cp.turn_id {
                return true;
            }
            messages.push(ChatMessage {
                role: "user".to_owned(),
                content: item.content.clone(),
                images: item.images.clone(),
                tool_calls: Vec::new(),
                tool_call_id: None,
            });
            false
        });
        if commit(host, sid, snapshot).await? {
            cp.messages.extend(messages);
            notify(host, sid).await;
            return Ok(());
        }
    }
    Err(conflict())
}

pub(crate) async fn take_local(
    host: &impl Host,
    sid: &str,
) -> Result<Vec<PreModelMessage>, HostError> {
    for _ in 0..MAX_ATTEMPTS {
        let mut snapshot = load(host, sid).await?;
        let state = &mut snapshot.state;
        let mut messages = Vec::new();
        state.items.retain(|item| {
            if item.mode != FollowUpMode::Steer || state.in_flight.contains_key(&item.id) {
                return true;
            }
            messages.push(PreModelMessage {
                automation: None,
                content: item.content.clone(),
                images: item.images.clone(),
                attachments: item.attachments.clone(),
                visible: true,
                expire_on_compact: false,
                continuation: Default::default(),
            });
            false
        });
        if messages.is_empty() {
            return Ok(messages);
        }
        if commit(host, sid, snapshot).await? {
            notify(host, sid).await;
            return Ok(messages);
        }
    }
    Err(conflict())
}

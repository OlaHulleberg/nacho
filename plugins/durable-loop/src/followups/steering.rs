use super::*;
use crate::attachments;
use nacho_contracts::agent::{ExternalSteerReq, FollowUpDelivery, InputDelivery, PreModelMessage};
use nacho_contracts::llm::ChatMessage;
use nacho_contracts::topics;
use serde_json::json;

pub enum Target {
    Other,
    Waiting,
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
        return Ok(Target::Waiting);
    }
    let Some(cp) = store::load(host, sid).await? else {
        return Ok(Target::Waiting);
    };
    Ok(match cp.phase {
        LoopPhase::PendingExternal { service } => Target::External {
            service,
            turn_id: cp.turn_id,
            vision: cp.supports_vision.unwrap_or(true),
        },
        LoopPhase::PendingModel | LoopPhase::PendingExec { .. } => Target::Local,
        _ => Target::Waiting,
    })
}

impl Target {
    pub(super) fn reserve(&self, state: &mut StoredState, id: &str) -> Result<(), HostError> {
        let Self::External { turn_id, .. } = self else {
            return Ok(());
        };
        state.released.remove(id);
        let already_declined = state.declined.get(id) == Some(turn_id);
        let item = find_mut(state, id)?;
        if !item.audio.is_empty() || already_declined {
            item.delivery = FollowUpDelivery::Declined;
            state.declined.insert(id.to_owned(), *turn_id);
        } else {
            item.delivery = FollowUpDelivery::Sending;
            state.in_flight.insert(id.to_owned(), *turn_id);
        }
        Ok(())
    }

    pub(crate) async fn dispatch(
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
        if item.delivery != FollowUpDelivery::Sending {
            return Ok(result);
        }
        let mut images = item.images.clone();
        let declined = InputDelivery {
            session_id: sid.clone(),
            turn_id: *turn_id,
            id: id.to_owned(),
            delivered: false,
        };
        let suffix =
            match attachments::resolve(host, sid, &item.attachments, *vision, &mut images).await {
                Ok(suffix) => suffix,
                Err(error) => {
                    receive(host, declined).await?;
                    return Err(error);
                }
            };
        let mut prompt = attachments::append_attachment_suffix(&item.content, &suffix);
        if !vision && !images.is_empty() {
            prompt = crate::hooks::text_without_images(&prompt, images.len());
            images.clear();
        }
        crate::hooks::append_model_notices(host, sid, &mut prompt).await;
        let input = ExternalSteerReq {
            answers: None,
            session_id: sid.clone(),
            turn_id: *turn_id,
            id: id.to_owned(),
            prompt,
            images,
        };
        if rejected(host, service, &input).await? {
            receive(host, declined).await?;
        }
        let current = after_dispatch(host, sid, id, *turn_id).await?;
        Ok(response(sid, &current.state, result.item_id))
    }
}

async fn rejected(
    host: &impl Host,
    service: &str,
    input: &ExternalSteerReq,
) -> Result<bool, HostError> {
    let outcome = host
        .call(service, "steer_external_turn", encode(input)?)
        .await;
    Ok(match outcome {
        Ok(value) => value["accepted"] == false,
        Err(_) => true,
    })
}

async fn after_dispatch(
    host: &impl Host,
    sid: &str,
    id: &str,
    turn_id: u64,
) -> Result<Snapshot, HostError> {
    let current = load(host, sid).await?;
    if current.state.in_flight.get(id) != Some(&turn_id) {
        return Ok(current);
    }
    if store::status(host, sid).await?.running
        && store::load(host, sid).await?.is_some_and(|cp| {
            cp.turn_id == turn_id && matches!(cp.phase, LoopPhase::PendingExternal { .. })
        })
    {
        return Ok(current);
    }
    settle(host, sid, turn_id, Settlement::ExternalOnly).await?;
    load(host, sid).await
}

pub(super) async fn notify(host: &impl Host, sid: &str) {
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
        let Some(item) = state.receipt(&receipt)? else {
            return Ok(());
        };
        if !commit(host, sid, snapshot).await? {
            continue;
        }
        if receipt.delivered {
            let mut payload = attachments::user_payload(
                &item.content,
                &item.images,
                &item.audio,
                &item.attachments,
            );
            payload["steer_id"] = json!(item.id);
            payload["turn_id"] = json!(receipt.turn_id);
            store::append(host, sid, "user_message", payload).await?;
        }
        notify(host, sid).await;
        return Ok(());
    }
    Err(conflict())
}

enum Settlement {
    ExternalOnly,
    Release,
    Finish,
}

pub(crate) async fn release(host: &impl Host, sid: &str, through: u64) -> Result<(), HostError> {
    settle(host, sid, through, Settlement::Release).await?;
    Ok(())
}

pub(crate) async fn finish(host: &impl Host, cp: &mut LoopCheckpoint) -> Result<(), HostError> {
    let messages = settle(host, &cp.session_id, cp.turn_id, Settlement::Finish).await?;
    cp.messages.extend(messages);
    Ok(())
}

fn unlock(state: &mut StoredState, through: u64, mode: &Settlement) -> bool {
    let mut changed = false;
    for item in &mut state.items {
        if item.mode == FollowUpMode::Steer
            && state
                .in_flight
                .get(&item.id)
                .is_some_and(|turn| *turn <= through)
        {
            if let Some(turn) = state.in_flight.get(&item.id) {
                state.released.insert(item.id.clone(), *turn);
            }
            item.delivery = FollowUpDelivery::Waiting;
            changed = true;
        }
    }
    let before_flight = state.in_flight.len();
    state.in_flight.retain(|_, turn| *turn > through);
    changed |= before_flight != state.in_flight.len();
    if !matches!(mode, Settlement::ExternalOnly) {
        let before_declined = state.declined.len();
        state.declined.retain(|_, turn| *turn > through);
        changed |= before_declined != state.declined.len();
        for item in &mut state.items {
            if item.delivery == FollowUpDelivery::Declined && !state.declined.contains_key(&item.id)
            {
                item.delivery = FollowUpDelivery::Waiting;
                changed = true;
            }
        }
    }
    changed
}

async fn settle(
    host: &impl Host,
    sid: &str,
    through: u64,
    mode: Settlement,
) -> Result<Vec<ChatMessage>, HostError> {
    for _ in 0..MAX_ATTEMPTS {
        let mut snapshot = load(host, sid).await?;
        let state = &mut snapshot.state;
        let changed = unlock(state, through, &mode);
        let mut messages = Vec::new();
        state.recorded.retain(|(turn, item)| {
            if !matches!(mode, Settlement::Finish) || *turn != through {
                return true;
            }
            messages.push(ChatMessage {
                role: "user".to_owned(),
                content: item.content.clone(),
                audio: item.audio.clone(),
                images: item.images.clone(),
                tool_calls: Vec::new(),
                tool_call_id: None,
            });
            false
        });
        if !changed && messages.is_empty() {
            return Ok(messages);
        }
        if commit(host, sid, snapshot).await? {
            notify(host, sid).await;
            return Ok(messages);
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
            state.declined.remove(&item.id);
            state.released.remove(&item.id);
            messages.push(PreModelMessage {
                automation: None,
                content: item.content.clone(),
                audio: item.audio.clone(),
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

impl StoredState {
    pub fn settle_turn(&mut self, through: u64) -> bool {
        unlock(self, through, &Settlement::Release)
    }
}

impl StoredState {
    pub fn receipt(&mut self, receipt: &InputDelivery) -> Result<Option<FollowUpItem>, HostError> {
        let late = receipt.delivered
            && !self.in_flight.contains_key(&receipt.id)
            && self.released.get(&receipt.id) == Some(&receipt.turn_id)
            && self
                .items
                .iter()
                .any(|it| it.id == receipt.id && it.delivery == FollowUpDelivery::Waiting);
        if !late && self.in_flight.get(&receipt.id) != Some(&receipt.turn_id) {
            return Ok(None);
        }
        self.in_flight.remove(&receipt.id);
        self.released.remove(&receipt.id);
        let index = find_index(self, &receipt.id)?;
        let mut item = self.items.remove(index);
        if receipt.delivered {
            self.declined.remove(&item.id);
            self.recorded.push((receipt.turn_id, item.clone()));
        } else {
            item.delivery = FollowUpDelivery::Declined;
            self.declined.insert(item.id.clone(), receipt.turn_id);
            self.items.insert(index, item.clone());
        }

        Ok(Some(item))
    }
}

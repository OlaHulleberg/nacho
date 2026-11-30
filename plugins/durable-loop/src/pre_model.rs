use nacho_contracts::agent::{
    LoopCheckpoint, LoopPhase, PreModelMessage, PreModelPayload, PreModelPhase,
};
use nacho_contracts::llm::ChatMessage;
use nacho_contracts::topics;
use serde_json::json;

use crate::host::{Host, HostError, decode, encode};
use crate::steer;
use crate::store;

pub(crate) async fn drain<H: Host>(
    host: &H,
    checkpoint: &mut LoopCheckpoint,
    phase: PreModelPhase,
) -> Result<bool, HostError> {
    let mut append = collect_external(host, checkpoint, phase).await?;
    let (steers, last_seq) =
        steer::pending(host, &checkpoint.session_id, checkpoint.steer_seq).await?;
    append.extend(steers);
    if append.is_empty() {
        return Ok(false);
    }
    checkpoint.steer_seq = last_seq;
    if phase == PreModelPhase::BeforeStep {
        checkpoint.drained_step = Some(checkpoint.step);
    }
    apply_messages(checkpoint, &append, phase);
    store::save(host, checkpoint).await?;
    log_appended(host, &checkpoint.session_id, &append).await?;
    Ok(true)
}

async fn collect_external<H: Host>(
    host: &H,
    checkpoint: &LoopCheckpoint,
    phase: PreModelPhase,
) -> Result<Vec<PreModelMessage>, HostError> {
    let payload = PreModelPayload {
        session_id: checkpoint.session_id.clone(),
        turn_id: checkpoint.turn_id,
        step: checkpoint.step,
        phase,
        append: Vec::new(),
    };
    let intercepted = host
        .emit_intercept(topics::AGENT_PRE_MODEL, encode(&payload)?)
        .await
        .and_then(decode::<PreModelPayload>);
    Ok(intercepted.map(|result| result.append).unwrap_or_default())
}

fn apply_messages(
    checkpoint: &mut LoopCheckpoint,
    messages: &[PreModelMessage],
    phase: PreModelPhase,
) {
    for msg in messages {
        checkpoint.messages.push(ChatMessage {
            role: "user".to_owned(),
            content: msg.content.clone(),
            images: msg.images.clone(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        });
    }
    if phase == PreModelPhase::BeforeFinish {
        checkpoint.phase = LoopPhase::PendingModel;
    }
}

async fn log_appended<H: Host>(
    host: &H,
    session_id: &str,
    messages: &[PreModelMessage],
) -> Result<(), HostError> {
    for msg in messages {
        let kind = if msg.visible {
            "user_message"
        } else {
            "context_message"
        };
        let payload = if msg.images.is_empty() {
            json!({"role": "user", "content": msg.content})
        } else {
            json!({"role": "user", "content": msg.content, "images": msg.images})
        };
        store::append(host, session_id, kind, payload).await?;
    }
    Ok(())
}

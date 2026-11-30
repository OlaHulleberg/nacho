use nacho_contracts::agent::{
    LoopCheckpoint, LoopPhase, PreModelMessage, PreModelPayload, PreModelPhase,
};
use nacho_contracts::llm::ChatMessage;
use nacho_contracts::storage::KvBatchOp;
use nacho_contracts::topics;
use serde_json::json;

use crate::host::{Host, HostError, decode, encode};
use crate::inbox;
use crate::store::{self, MAX_CAS_ATTEMPTS};

const RESERVED_NAMESPACES: [&str; 5] = [
    "checkpoints",
    "loop_checkpoints",
    "loop_status",
    "loop_stream",
    "loop_inbox",
];

pub(crate) async fn drain<H: Host>(
    host: &H,
    checkpoint: &mut LoopCheckpoint,
    phase: PreModelPhase,
    base_system_prompt: Option<&str>,
) -> Result<bool, HostError> {
    for _ in 0..MAX_CAS_ATTEMPTS {
        let (loaded, version) = store::load_versioned(host, &checkpoint.session_id).await?;
        let mut current = loaded.ok_or_else(|| {
            HostError::new(
                "no_checkpoint",
                format!("no checkpoint for session {}", checkpoint.session_id),
            )
        })?;
        let external = collect_external(host, &current, phase, base_system_prompt).await?;
        validate_external_kv_ops(&external.kv_ops)?;
        let (steer_msgs, steer_op) = inbox::contribute(host, &current.session_id).await?;
        let mut append = external.append;
        append.extend(steer_msgs);
        let mut kv_ops = external.kv_ops;
        if let Some(op) = steer_op {
            kv_ops.push(op);
        }
        if append.is_empty() && kv_ops.is_empty() {
            *checkpoint = current;
            return Ok(false);
        }
        apply_messages(&mut current, &append, phase);
        let mut batch_ops = Vec::with_capacity(1 + kv_ops.len());
        batch_ops.push(store::checkpoint_put_op(&current, version)?);
        batch_ops.extend(kv_ops);
        if store::commit_batch(host, batch_ops).await? {
            *checkpoint = current;
            log_appended(host, &checkpoint.session_id, &append).await?;
            return Ok(!append.is_empty());
        }
    }
    Err(HostError::new(
        "cas_conflict",
        "pre_model drain exceeded CAS retry attempts",
    ))
}

async fn collect_external<H: Host>(
    host: &H,
    checkpoint: &LoopCheckpoint,
    phase: PreModelPhase,
    base_system_prompt: Option<&str>,
) -> Result<PreModelPayload, HostError> {
    let head_system_prompt = checkpoint
        .messages
        .first()
        .filter(|msg| msg.role == "system")
        .map(|msg| msg.content.clone());
    let base_system_prompt = if phase == PreModelPhase::BeforeStep && head_system_prompt.is_some() {
        base_system_prompt.map(str::to_owned)
    } else {
        None
    };
    let payload = PreModelPayload {
        session_id: checkpoint.session_id.clone(),
        turn_id: checkpoint.turn_id,
        step: checkpoint.step,
        phase,
        head_system_prompt,
        base_system_prompt,
        append: Vec::new(),
        kv_ops: Vec::new(),
    };
    match host
        .emit_intercept(topics::AGENT_PRE_MODEL, encode(&payload)?)
        .await
    {
        Ok(value) => decode(value),
        Err(_) => Ok(payload),
    }
}

fn validate_external_kv_ops(ops: &[KvBatchOp]) -> Result<(), HostError> {
    for op in ops {
        let ns = match op {
            KvBatchOp::Put { namespace, .. } | KvBatchOp::Delete { namespace, .. } => {
                namespace.as_str()
            }
        };
        if RESERVED_NAMESPACES.contains(&ns) {
            return Err(HostError::new(
                "forbidden",
                format!("agent.pre_model kv_ops cannot target reserved namespace '{ns}'"),
            ));
        }
    }
    Ok(())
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
    if phase == PreModelPhase::BeforeFinish && !messages.is_empty() {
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

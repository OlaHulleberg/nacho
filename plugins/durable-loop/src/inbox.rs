use nacho_contracts::agent::{LoopCheckpoint, SteerItem, SteerReq};
use nacho_contracts::llm::{ChatMessage, ImageAttachment};
use nacho_contracts::services;
use nacho_contracts::storage::{KvBatchOp, KvBatchReq, KvBatchRes, KvGetReq, KvGetRes};
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_json};
use crate::store;

const INBOX_NS: &str = "loop_inbox";
const MAX_CAS_ATTEMPTS: usize = 8;

pub(crate) async fn enqueue<H: Host>(host: &H, request: &SteerReq) -> Result<usize, HostError> {
    for _ in 0..MAX_CAS_ATTEMPTS {
        let (mut items, version) = read_inbox(host, &request.session_id).await?;
        items.push(SteerItem {
            prompt: request.prompt.clone(),
            images: request.images.clone(),
            id: request.id.clone(),
        });
        let queued = items.len();
        if write_inbox_cas(host, &request.session_id, &items, version).await? {
            return Ok(queued);
        }
    }
    Err(HostError::new(
        "inbox_conflict",
        format!("too many conflicts updating inbox for {}", request.session_id),
    ))
}

#[cfg(test)]
pub(crate) async fn peek<H: Host>(
    host: &H,
    session_id: &str,
) -> Result<Vec<SteerItem>, HostError> {
    Ok(read_inbox(host, session_id).await?.0)
}

pub(crate) async fn save_turn_with_inbox<H: Host>(
    host: &H,
    checkpoint: &mut LoopCheckpoint,
    prompt_payload: Value,
) -> Result<(), HostError> {
    let (steers, version) = read_inbox(host, &checkpoint.session_id).await?;
    let count = steers.len();
    let steer_payloads = insert_before_prompt(checkpoint, steers);
    store::save(host, checkpoint).await?;
    store::start_turn(host, &checkpoint.session_id).await;
    for payload in steer_payloads {
        store::append(host, &checkpoint.session_id, "user_message", payload).await?;
    }
    store::append(host, &checkpoint.session_id, "user_message", prompt_payload).await?;
    if count > 0 {
        remove_prefix_cas(host, &checkpoint.session_id, count, version).await?;
    }
    Ok(())
}

fn insert_before_prompt(checkpoint: &mut LoopCheckpoint, steers: Vec<SteerItem>) -> Vec<Value> {
    if steers.is_empty() {
        return Vec::new();
    }
    let prompt = checkpoint.messages.pop();
    let mut payloads = Vec::with_capacity(steers.len());
    for item in steers {
        payloads.push(user_message_payload(&item.prompt, &item.images));
        checkpoint.messages.push(ChatMessage {
            role: "user".to_owned(),
            content: item.prompt,
            images: item.images,
            tool_calls: Vec::new(),
            tool_call_id: None,
        });
    }
    if let Some(prompt_msg) = prompt {
        checkpoint.messages.push(prompt_msg);
    }
    payloads
}

pub(crate) async fn drain_and_persist<H: Host>(
    host: &H,
    checkpoint: &mut LoopCheckpoint,
) -> Result<(), HostError> {
    let (steers, version) = read_inbox(host, &checkpoint.session_id).await?;
    if steers.is_empty() {
        return Ok(());
    }
    let count = steers.len();
    apply_steers(host, checkpoint, steers).await?;
    remove_prefix_cas(host, &checkpoint.session_id, count, version).await
}

async fn apply_steers<H: Host>(
    host: &H,
    checkpoint: &mut LoopCheckpoint,
    steers: Vec<SteerItem>,
) -> Result<(), HostError> {
    let mut payloads = Vec::with_capacity(steers.len());
    for item in steers {
        payloads.push(user_message_payload(&item.prompt, &item.images));
        checkpoint.messages.push(ChatMessage {
            role: "user".to_owned(),
            content: item.prompt,
            images: item.images,
            tool_calls: Vec::new(),
            tool_call_id: None,
        });
    }
    store::save(host, checkpoint).await?;
    for payload in payloads {
        store::append(host, &checkpoint.session_id, "user_message", payload).await?;
    }
    Ok(())
}

async fn remove_prefix_cas<H: Host>(
    host: &H,
    session_id: &str,
    count: usize,
    initial_version: u64,
) -> Result<(), HostError> {
    if write_inbox_cas(host, session_id, &[], initial_version).await? {
        return Ok(());
    }
    for _ in 0..MAX_CAS_ATTEMPTS {
        let (items, version) = read_inbox(host, session_id).await?;
        let remaining = items.into_iter().skip(count).collect::<Vec<_>>();
        if write_inbox_cas(host, session_id, &remaining, version).await? {
            return Ok(());
        }
    }
    Err(HostError::new(
        "inbox_conflict",
        format!("too many conflicts draining inbox for {session_id}"),
    ))
}

async fn read_inbox<H: Host>(
    host: &H,
    session_id: &str,
) -> Result<(Vec<SteerItem>, u64), HostError> {
    let request = KvGetReq {
        namespace: INBOX_NS.to_owned(),
        key: session_id.to_owned(),
    };
    let response: KvGetRes = call_json(host, services::STORAGE, "kv_get", &request).await?;
    let items = match response.value {
        Some(value) => serde_json::from_value(value)
            .map_err(|error| HostError::new("inbox_decode", error.to_string()))?,
        None => Vec::new(),
    };
    Ok((items, response.version))
}

async fn write_inbox_cas<H: Host>(
    host: &H,
    session_id: &str,
    items: &[SteerItem],
    expected_version: u64,
) -> Result<bool, HostError> {
    let value = serde_json::to_value(items)
        .map_err(|error| HostError::new("inbox_encode", error.to_string()))?;
    let request = KvBatchReq {
        ops: vec![KvBatchOp::Put {
            namespace: INBOX_NS.to_owned(),
            key: session_id.to_owned(),
            value,
            expected_version: Some(expected_version),
        }],
    };
    let response: KvBatchRes = call_json(host, services::STORAGE, "kv_batch", &request).await?;
    Ok(response.applied)
}

fn user_message_payload(prompt: &str, images: &[ImageAttachment]) -> Value {
    if images.is_empty() {
        json!({"role": "user", "content": prompt})
    } else {
        json!({"role": "user", "content": prompt, "images": images})
    }
}

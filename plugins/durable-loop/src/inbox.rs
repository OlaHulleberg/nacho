use nacho_contracts::agent::{PreModelMessage, SteerItem, SteerReq, SteerRes};
use nacho_contracts::services;
use nacho_contracts::storage::{KvBatchOp, KvGetReq, KvGetRes};

use crate::host::{Host, HostError, call_json, encode};
use crate::store::{self, MAX_CAS_ATTEMPTS};

pub(crate) const INBOX_NS: &str = "loop_inbox";

pub(crate) async fn enqueue<H: Host>(host: &H, request: SteerReq) -> Result<SteerRes, HostError> {
    if request.session_id.trim().is_empty() {
        return Err(HostError::new("invalid_input", "session_id is required"));
    }
    if request.prompt.trim().is_empty() && request.images.is_empty() {
        return Err(HostError::new(
            "invalid_input",
            "prompt or images is required",
        ));
    }
    let item = SteerItem {
        prompt: request.prompt,
        images: request.images,
    };
    for _ in 0..MAX_CAS_ATTEMPTS {
        let (mut items, version) = load_raw(host, &request.session_id).await?;
        items.push(item.clone());
        let queued = items.len();
        let op = KvBatchOp::Put {
            namespace: INBOX_NS.to_owned(),
            key: request.session_id.clone(),
            value: encode(&items)?,
            expected_version: Some(version),
        };
        if store::commit_batch(host, vec![op]).await? {
            return Ok(SteerRes { queued });
        }
    }
    Err(HostError::new(
        "cas_conflict",
        "steer inbox exceeded CAS retry attempts",
    ))
}

pub(crate) async fn contribute<H: Host>(
    host: &H,
    session_id: &str,
) -> Result<(Vec<PreModelMessage>, Option<KvBatchOp>), HostError> {
    let (items, version) = load_raw(host, session_id).await?;
    if items.is_empty() {
        return Ok((Vec::new(), None));
    }
    let messages = items
        .into_iter()
        .map(|item| PreModelMessage {
            content: item.prompt,
            images: item.images,
            visible: true,
        })
        .collect();
    Ok((messages, Some(delete_op(session_id, version))))
}

pub(crate) fn delete_op(session_id: &str, expected_version: u64) -> KvBatchOp {
    KvBatchOp::Delete {
        namespace: INBOX_NS.to_owned(),
        key: session_id.to_owned(),
        expected_version: Some(expected_version),
    }
}

pub(crate) async fn load_raw<H: Host>(
    host: &H,
    session_id: &str,
) -> Result<(Vec<SteerItem>, u64), HostError> {
    let request = KvGetReq {
        namespace: INBOX_NS.to_owned(),
        key: session_id.to_owned(),
    };
    let response: KvGetRes = call_json(host, services::STORAGE, "kv_get", &request).await?;
    match response.value {
        Some(value) => {
            let items: Vec<SteerItem> = serde_json::from_value(value)
                .map_err(|error| HostError::new("inbox_decode", error.to_string()))?;
            Ok((items, response.version))
        }
        None => Ok((Vec::new(), 0)),
    }
}

use nacho_contracts::agent::LoopCheckpoint;
use nacho_contracts::services;
use nacho_contracts::session::{
    AppendEventReq, CheckpointGetReq, CheckpointGetRes, CheckpointSaveReq,
};
use nacho_contracts::storage::{
    KvBatchOp, KvBatchReq, KvBatchRes, KvDeleteReq, KvGetReq, KvGetRes,
};
use nacho_contracts::tools::TurnStatusRes;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::host::{Host, HostError, call_json, call_void};

pub(crate) const CHECKPOINTS_NS: &str = "checkpoints";
pub(crate) const MAX_CAS_ATTEMPTS: usize = 16;
const STATUS_NS: &str = "loop_status";
const STREAM_NS: &str = "loop_stream";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct LoopStatus {
    #[serde(default)]
    pub running: bool,
    #[serde(default)]
    pub cancel: bool,
    #[serde(default)]
    pub step: u32,
    #[serde(default)]
    pub detail: Option<String>,
}

pub(crate) async fn load<H: Host>(
    host: &H,
    session_id: &str,
) -> Result<Option<LoopCheckpoint>, HostError> {
    let request = CheckpointGetReq {
        session_id: session_id.to_owned(),
    };
    let response: CheckpointGetRes =
        call_json(host, services::SESSION, "get_checkpoint", &request).await?;
    match response.checkpoint {
        Some(value) => serde_json::from_value(value)
            .map(Some)
            .map_err(|error| HostError::new("checkpoint_decode", error.to_string())),
        None => Ok(None),
    }
}

pub(crate) async fn load_versioned<H: Host>(
    host: &H,
    session_id: &str,
) -> Result<(Option<LoopCheckpoint>, u64), HostError> {
    let request = KvGetReq {
        namespace: CHECKPOINTS_NS.to_owned(),
        key: session_id.to_owned(),
    };
    let response: KvGetRes = call_json(host, services::STORAGE, "kv_get", &request).await?;
    match response.value {
        Some(value) => {
            let parsed = serde_json::from_value(value)
                .map_err(|error| HostError::new("checkpoint_decode", error.to_string()))?;
            Ok((Some(parsed), response.version))
        }
        None => Ok((None, 0)),
    }
}

pub(crate) fn checkpoint_put_op(
    checkpoint: &LoopCheckpoint,
    expected_version: u64,
) -> Result<KvBatchOp, HostError> {
    let value = serde_json::to_value(checkpoint)
        .map_err(|error| HostError::new("checkpoint_encode", error.to_string()))?;
    Ok(KvBatchOp::Put {
        namespace: CHECKPOINTS_NS.to_owned(),
        key: checkpoint.session_id.clone(),
        value,
        expected_version: Some(expected_version),
    })
}

pub(crate) async fn commit_batch<H: Host>(
    host: &H,
    ops: Vec<KvBatchOp>,
) -> Result<bool, HostError> {
    if ops.is_empty() {
        return Ok(true);
    }
    let response: KvBatchRes =
        call_json(host, services::STORAGE, "kv_batch", &KvBatchReq { ops }).await?;
    Ok(response.applied)
}

pub(crate) async fn save<H: Host>(host: &H, checkpoint: &LoopCheckpoint) -> Result<(), HostError> {
    let value = serde_json::to_value(checkpoint)
        .map_err(|error| HostError::new("checkpoint_encode", error.to_string()))?;
    let request = CheckpointSaveReq {
        session_id: checkpoint.session_id.clone(),
        checkpoint: value,
    };
    call_void(host, services::SESSION, "save_checkpoint", &request).await
}

pub(crate) async fn append<H: Host>(
    host: &H,
    session_id: &str,
    kind: &str,
    payload: Value,
) -> Result<(), HostError> {
    let request = AppendEventReq {
        session_id: session_id.to_owned(),
        kind: kind.to_owned(),
        payload,
    };
    call_void(host, services::SESSION, "append_event", &request).await
}

pub(crate) async fn start_turn<H: Host>(host: &H, session_id: &str) {
    let _ = update_status_cas(host, session_id, |status| {
        status.running = true;
        status.cancel = false;
        status.step = 0;
        status.detail = None;
    })
    .await;
}

pub(crate) async fn resume_turn<H: Host>(host: &H, session_id: &str, step: u32) {
    let _ = update_status_cas(host, session_id, |status| {
        status.running = true;
        status.step = step;
    })
    .await;
}

pub(crate) async fn touch<H: Host>(host: &H, checkpoint: &LoopCheckpoint) {
    let step = checkpoint.step;
    let _ = update_status_cas(host, &checkpoint.session_id, |status| {
        status.running = true;
        status.step = step;
    })
    .await;
}

pub(crate) async fn finish_turn<H: Host>(host: &H, session_id: &str) {
    clear_stream(host, session_id).await;
    let _ = update_status_cas(host, session_id, |status| {
        status.running = false;
        status.cancel = false;
    })
    .await;
}

pub(crate) async fn clear_stream<H: Host>(host: &H, session_id: &str) {
    let request = KvDeleteReq {
        namespace: STREAM_NS.to_owned(),
        key: session_id.to_owned(),
    };
    let _ = call_void(host, services::STORAGE, "kv_delete", &request).await;
}

pub(crate) async fn is_cancelled<H: Host>(host: &H, session_id: &str) -> bool {
    load_status(host, session_id).await.cancel
}

pub(crate) async fn cancel<H: Host>(host: &H, session_id: &str) -> Result<(), HostError> {
    update_status_cas(host, session_id, |status| {
        status.cancel = true;
        status.detail = Some("cancel requested".to_owned());
    })
    .await
}

pub(crate) async fn status<H: Host>(
    host: &H,
    session_id: &str,
) -> Result<TurnStatusRes, HostError> {
    let (status, _) = get_status_versioned(host, session_id).await?;
    let status = status.unwrap_or_default();
    Ok(TurnStatusRes {
        session_id: session_id.to_owned(),
        running: status.running,
        step: status.step,
        detail: status.detail,
    })
}

async fn update_status_cas<H, F>(host: &H, session_id: &str, mut mutate: F) -> Result<(), HostError>
where
    H: Host,
    F: FnMut(&mut LoopStatus),
{
    for _ in 0..MAX_CAS_ATTEMPTS {
        let (current, version) = get_status_versioned(host, session_id).await?;
        let mut next = current.unwrap_or_default();
        mutate(&mut next);
        let value = serde_json::to_value(&next)
            .map_err(|error| HostError::new("status_encode", error.to_string()))?;
        let request = KvBatchReq {
            ops: vec![KvBatchOp::Put {
                namespace: STATUS_NS.to_owned(),
                key: session_id.to_owned(),
                value,
                expected_version: Some(version),
            }],
        };
        let response: KvBatchRes = call_json(host, services::STORAGE, "kv_batch", &request).await?;
        if response.applied {
            return Ok(());
        }
    }
    Err(HostError::new(
        "status_conflict",
        format!("too many conflicts updating status for {session_id}"),
    ))
}

async fn get_status_versioned<H: Host>(
    host: &H,
    session_id: &str,
) -> Result<(Option<LoopStatus>, u64), HostError> {
    let request = KvGetReq {
        namespace: STATUS_NS.to_owned(),
        key: session_id.to_owned(),
    };
    let response: KvGetRes = call_json(host, services::STORAGE, "kv_get", &request).await?;
    let status = match response.value {
        Some(value) => serde_json::from_value(value)
            .map(Some)
            .map_err(|error| HostError::new("status_decode", error.to_string()))?,
        None => None,
    };
    Ok((status, response.version))
}

async fn load_status<H: Host>(host: &H, session_id: &str) -> LoopStatus {
    get_status_versioned(host, session_id)
        .await
        .ok()
        .and_then(|(status, _)| status)
        .unwrap_or_default()
}

use nacho_contracts::agent::LoopCheckpoint;
use nacho_contracts::services;
use nacho_contracts::session::{
    AppendEventReq, CheckpointGetReq, CheckpointGetRes, CheckpointSaveReq,
};
use serde_json::Value;

use crate::host::{Host, HostError, call_json, call_void};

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

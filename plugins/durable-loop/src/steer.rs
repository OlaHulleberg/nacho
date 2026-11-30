use nacho_contracts::agent::{PreModelMessage, SteerReq};
use nacho_contracts::llm::ImageAttachment;
use nacho_contracts::services;
use nacho_contracts::storage::{LogAppendReq, LogEntry, LogReadReq, LogReadRes};
use serde::{Deserialize, Serialize};

use crate::host::{Host, HostError, call_json, call_void, decode, encode};

const STEER_STREAM_PREFIX: &str = "loop_steer";

#[derive(Serialize, Deserialize)]
struct SteerEntry {
    prompt: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    images: Vec<ImageAttachment>,
}

fn stream(session_id: &str) -> String {
    format!("{STEER_STREAM_PREFIX}/{session_id}")
}

pub(crate) async fn enqueue<H: Host>(host: &H, request: SteerReq) -> Result<(), HostError> {
    if request.session_id.trim().is_empty() {
        return Err(HostError::new("invalid_input", "session_id is required"));
    }
    if request.prompt.trim().is_empty() && request.images.is_empty() {
        return Err(HostError::new(
            "invalid_input",
            "prompt or images is required",
        ));
    }
    let entry = SteerEntry {
        prompt: request.prompt,
        images: request.images,
    };
    let append = LogAppendReq {
        stream: stream(&request.session_id),
        data: encode(&entry)?,
    };
    call_void(host, services::STORAGE, "log_append", &append).await
}

pub(crate) async fn pending<H: Host>(
    host: &H,
    session_id: &str,
    cursor: u64,
) -> Result<(Vec<PreModelMessage>, u64), HostError> {
    let entries = read_after(host, session_id, cursor).await?;
    let last = entries.last().map_or(cursor, |entry| entry.seq);
    let messages = entries
        .into_iter()
        .map(|entry| -> Result<PreModelMessage, HostError> {
            let steer: SteerEntry = decode(entry.data)?;
            Ok(PreModelMessage {
                content: steer.prompt,
                images: steer.images,
                visible: true,
            })
        })
        .collect::<Result<Vec<_>, HostError>>()?;
    Ok((messages, last))
}

async fn read_after<H: Host>(
    host: &H,
    session_id: &str,
    cursor: u64,
) -> Result<Vec<LogEntry>, HostError> {
    let request = LogReadReq {
        stream: stream(session_id),
        after_seq: cursor,
        limit: None,
    };
    let response: LogReadRes = call_json(host, services::STORAGE, "log_read", &request).await?;
    Ok(response.entries)
}

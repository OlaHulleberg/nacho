pub(crate) mod followups;

use nacho_contracts::file_store::AttachmentRef;
use nacho_contracts::llm::ImageAttachment;
use nacho_contracts::services;
use nacho_contracts::storage::{KvDeleteReq, KvGetReq, KvGetRes, KvPutReq, LogReadRes, LogTailQuery, LogTailReq};
use serde::{Deserialize, Serialize};

use crate::host::{Host, HostError, call_json, call_void, encode};

pub(crate) const NEW_THREAD: &str = "";
const NAMESPACE: &str = "loop_pending_user";
const MAX_AGE_SECS: u64 = 600;

#[derive(Serialize, Deserialize)]
pub(crate) struct PendingUser {
    pub after_seq: u64,
    pub prompt: String,
    pub attachments: Vec<String>,
    created_at: u64,
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn now() -> u64 {
    0
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn now() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub(crate) async fn save<H: Host>(
    host: &H,
    session_id: &str,
    prompt: &str,
    images: &[ImageAttachment],
    files: &[AttachmentRef],
) -> Result<u64, HostError> {
    let pending = PendingUser {
        after_seq: last_sequence(host, session_id).await,
        prompt: prompt.to_owned(),
        attachments: images
            .iter()
            .map(|image| image.name.clone())
            .chain(files.iter().map(|file| file.name.clone()))
            .collect(),
        created_at: now(),
    };
    let request = KvPutReq {
        namespace: NAMESPACE.to_owned(),
        key: session_id.to_owned(),
        value: encode(&pending)?,
    };
    call_void(host, services::STORAGE, "kv_put", &request).await?;
    Ok(pending.after_seq)
}

pub(crate) async fn last_sequence<H: Host>(host: &H, session_id: &str) -> u64 {
    if session_id == NEW_THREAD {
        return 0;
    }
    let tail = LogTailQuery {
        tail: LogTailReq {
            stream: format!("session:{session_id}"),
            limit: 1,
        },
        sequence_only: true,
        before_seq: None,
    };
    if let Ok(log) = call_json::<_, _, LogReadRes>(host, services::STORAGE, "log_tail", &tail).await
    {
        return log.entries.last().map_or(0, |entry| entry.seq);
    }
    let req = nacho_contracts::session::GetEventsReq {
        session_id: session_id.to_owned(),
        after_seq: 0,
        limit: None,
    };
    call_json::<_, _, nacho_contracts::session::GetEventsRes>(
        host,
        services::SESSION,
        "get_events",
        &req,
    )
    .await
    .ok()
    .and_then(|log| log.events.last().map(|entry| entry.seq))
    .unwrap_or_default()
}

pub(crate) async fn load<H: Host>(host: &H, session_id: Option<&str>) -> Option<PendingUser> {
    let request = KvGetReq {
        namespace: NAMESPACE.to_owned(),
        key: session_id.unwrap_or(NEW_THREAD).to_owned(),
    };
    let response: KvGetRes = call_json(host, services::STORAGE, "kv_get", &request)
        .await
        .ok()?;
    let draft: PendingUser = serde_json::from_value(response.value?).ok()?;
    (now().saturating_sub(draft.created_at) < MAX_AGE_SECS).then_some(draft)
}

pub(crate) async fn clear<H: Host>(host: &H, session_id: &str) {
    let request = KvDeleteReq {
        namespace: NAMESPACE.to_owned(),
        key: session_id.to_owned(),
    };
    let _ = call_void(host, services::STORAGE, "kv_delete", &request).await;
}

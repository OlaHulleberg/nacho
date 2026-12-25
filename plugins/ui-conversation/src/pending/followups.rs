use std::collections::BTreeMap;

use nacho_contracts::agent::{FollowUpApplyReq, FollowUpListRes, FollowUpMode, FollowUpOp};
use nacho_contracts::storage::{
    KvCallLease, KvDeleteReq, KvListReq, KvListRes, KvMutation, KvPutReq,
};
use nacho_contracts::{services, topics};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::host::{Host, call_json, call_void};

const NAMESPACE: &str = "ui_pending_followups";
const PREVIEW_MAX_CHARS: usize = 240;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum PendingKind {
    Add,
    SetMode,
}

#[derive(Debug, Clone, Deserialize)]
struct StoredPending {
    #[serde(default = "default_kind")]
    kind: PendingKind,
    mode: FollowUpMode,
    #[serde(default)]
    text: String,
    #[serde(default)]
    audio: usize,
    #[serde(default)]
    files: usize,
}

fn default_kind() -> PendingKind {
    PendingKind::Add
}

#[derive(Debug, Clone)]
pub(crate) struct PendingAdd {
    pub id: String,
    pub mode: FollowUpMode,
    pub text: String,
    pub audio: usize,
    pub files: usize,
}

#[derive(Debug, Default, Clone)]
pub(crate) struct PendingState {
    pub adding: Vec<PendingAdd>,
    pub modes: BTreeMap<String, FollowUpMode>,
}

pub(crate) fn preview(content: &str, files: usize, audio: usize) -> String {
    let text = content.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().count() > PREVIEW_MAX_CHARS {
        let head: String = text.chars().take(PREVIEW_MAX_CHARS - 1).collect();
        return format!("{head}…");
    }
    if !text.is_empty() {
        return text;
    }
    if audio > 0 && files == 0 {
        return "Voice message".to_owned();
    }
    let total = files + audio;
    if total == 1 {
        "1 attachment".to_owned()
    } else {
        format!("{total} attachments")
    }
}

pub(crate) async fn stage(host: &impl Host, request: &FollowUpApplyReq) -> Option<String> {
    let (key, value) = match &request.op {
        FollowUpOp::Add {
            id: Some(id),
            mode,
            content,
            images,
            audio,
            attachments,
        } => {
            let files = images.len() + attachments.len();
            let audio_count = audio.len();
            let text = preview(content, files, audio_count);
            (
                format!("{}:add:{id}", request.session_id),
                json!({
                    "kind": PendingKind::Add,
                    "mode": mode,
                    "text": text,
                    "audio": audio_count,
                    "files": files
                }),
            )
        }
        FollowUpOp::SetMode { id, mode } => (
            format!("{}:mode:{id}", request.session_id),
            json!({
                "kind": PendingKind::SetMode,
                "mode": mode
            }),
        ),
        _ => return None,
    };
    let event = json!({"action":"followups", "session_id":request.session_id});
    let mut write = KvMutation::ephemeral(KvPutReq {
        namespace: NAMESPACE.into(),
        key: key.clone(),
        value,
    });
    write.lease = Some(KvCallLease {
        on_drop: Some(topics::UI_UPDATED.into()),
        event: event.clone(),
    });
    call_void(host, services::STORAGE, "kv_put", &write)
        .await
        .ok()?;
    let _ = host.emit(topics::UI_UPDATED, event).await;
    Some(key)
}

pub(crate) async fn clear(host: &impl Host, key: String) {
    let delete = KvMutation::ephemeral(KvDeleteReq {
        namespace: NAMESPACE.into(),
        key,
    });
    let _ = call_void(host, services::STORAGE, "kv_delete", &delete).await;
}

pub(crate) async fn load(
    host: &impl Host,
    session_id: &str,
    confirmed: &FollowUpListRes,
) -> PendingState {
    let prefix = format!("{session_id}:");
    let req = KvListReq {
        namespace: NAMESPACE.into(),
        prefix: prefix.clone(),
    };
    let Ok(result) = call_json::<_, _, KvListRes>(host, services::STORAGE, "kv_list", &req).await
    else {
        return PendingState::default();
    };
    let mut state = PendingState::default();
    for entry in result.entries {
        let Some(rest) = entry.key.strip_prefix(&prefix) else {
            continue;
        };
        let Ok(stored) = serde_json::from_value::<StoredPending>(entry.value) else {
            continue;
        };
        let id = parse_entry_id(rest);
        match stored.kind {
            PendingKind::Add => {
                if !confirmed.items.iter().any(|item| item.id == id) {
                    state.adding.push(PendingAdd {
                        id: id.to_owned(),
                        mode: stored.mode,
                        text: stored.text,
                        audio: stored.audio,
                        files: stored.files,
                    });
                }
            }
            PendingKind::SetMode => {
                if confirmed.items.iter().any(|item| item.id == id) {
                    state.modes.insert(id.to_owned(), stored.mode);
                }
            }
        }
    }
    state
}

fn parse_entry_id(rest: &str) -> &str {
    rest.strip_prefix("add:")
        .or_else(|| rest.strip_prefix("mode:"))
        .unwrap_or(rest)
}

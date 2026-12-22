use nacho_contracts::agent::{FollowUpApplyReq, FollowUpListRes, FollowUpMode, FollowUpOp};
use nacho_contracts::storage::{
    KvCallLease, KvDeleteReq, KvListReq, KvListRes, KvMutation, KvPutReq,
};
use nacho_contracts::{services, topics};
use serde::Deserialize;
use serde_json::json;

use crate::host::{Host, call_json, call_void};

const NAMESPACE: &str = "ui_pending_followups";

#[derive(Deserialize)]
pub(crate) struct Preview {
    pub mode: FollowUpMode,
    pub text: String,
}

pub(crate) fn preview(content: &str, attachment_count: usize) -> String {
    let text = content.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().count() > 80 {
        format!("{}…", text.chars().take(79).collect::<String>())
    } else if text.is_empty() {
        format!("{attachment_count} attachment(s)")
    } else {
        text
    }
}

pub(crate) async fn stage(host: &impl Host, request: &FollowUpApplyReq) -> Option<String> {
    let FollowUpOp::Add {
        id: Some(id),
        mode,
        content,
        images,
        audio,
        attachments,
    } = &request.op
    else {
        return None;
    };
    let key = format!("{}:{id}", request.session_id);
    let text = preview(content, images.len() + audio.len() + attachments.len());
    let event = json!({"action":"followups", "session_id":request.session_id});
    let mut write = KvMutation::ephemeral(KvPutReq {
        namespace: NAMESPACE.into(),
        key: key.clone(),
        value: json!({"mode":mode, "text":text}),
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
) -> Vec<Preview> {
    let req = KvListReq {
        namespace: NAMESPACE.into(),
        prefix: format!("{session_id}:"),
    };
    let Ok(result) = call_json::<_, _, KvListRes>(host, services::STORAGE, "kv_list", &req).await
    else {
        return Vec::new();
    };
    result
        .entries
        .into_iter()
        .filter_map(|entry| {
            let (owner, id) = entry.key.rsplit_once(':')?;
            if owner != session_id || confirmed.items.iter().any(|item| item.id == id) {
                return None;
            }
            serde_json::from_value(entry.value).ok()
        })
        .collect()
}

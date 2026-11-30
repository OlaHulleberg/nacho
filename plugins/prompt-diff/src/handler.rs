use nacho_contracts::agent::{
    PreModelMessage, PreModelPayload, PreModelPhase, SystemPromptPayload, SystemPromptSection,
};
use nacho_contracts::storage::{KvBatchOp, KvGetReq, KvGetRes};
use nacho_contracts::{services, topics};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::diff;
use crate::host::{Host, HostError, call_json, decode, encode};

pub(crate) const PRIORITY: i32 = 50;
pub(crate) const NAMESPACE: &str = "prompt_diff";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct LastSent {
    pub prompt: String,
}

pub(crate) async fn on_pre_model<H: Host>(host: &H, input: Value) -> Result<Value, HostError> {
    let mut payload: PreModelPayload = decode(input)?;
    if payload.phase != PreModelPhase::BeforeStep {
        return encode(&payload);
    }
    let Some(head) = payload.head_system_prompt.as_deref() else {
        return encode(&payload);
    };
    let current = build_current_prompt(
        host,
        &payload.session_id,
        payload.base_system_prompt.as_deref(),
    )
    .await;
    let (stored, version) = load_last(host, &payload.session_id).await;
    let baseline = stored.as_deref().unwrap_or(head);
    let Some(diff_text) = diff::format_update(baseline, &current) else {
        return encode(&payload);
    };
    payload.append.push(PreModelMessage {
        content: diff_text,
        images: Vec::new(),
        visible: false,
    });
    let value = encode(&LastSent { prompt: current })?;
    payload.kv_ops.push(KvBatchOp::Put {
        namespace: NAMESPACE.to_owned(),
        key: state_key(&payload.session_id),
        value,
        expected_version: Some(version),
    });
    encode(&payload)
}

async fn build_current_prompt<H: Host>(
    host: &H,
    session_id: &str,
    base: Option<&str>,
) -> String {
    let request = SystemPromptPayload {
        session_id: session_id.to_owned(),
        sections: Vec::new(),
    };
    let sections = match encode(&request) {
        Ok(encoded) => match host
            .emit_intercept(topics::AGENT_SYSTEM_PROMPT, encoded)
            .await
        {
            Ok(value) => serde_json::from_value::<SystemPromptPayload>(value)
                .map(|response| response.sections)
                .unwrap_or_default(),
            Err(_) => Vec::new(),
        },
        Err(_) => Vec::new(),
    };
    join_sections(base, sections)
}

fn join_sections(base: Option<&str>, sections: Vec<SystemPromptSection>) -> String {
    let mut parts = Vec::new();
    if let Some(base) = base {
        parts.push(base.to_owned());
    }
    for section in sections {
        let trimmed = section.text.trim();
        if !trimmed.is_empty() {
            parts.push(trimmed.to_owned());
        }
    }
    parts.join("\n")
}

async fn load_last<H: Host>(host: &H, session_id: &str) -> (Option<String>, u64) {
    let request = KvGetReq {
        namespace: NAMESPACE.to_owned(),
        key: state_key(session_id),
    };
    let Ok(response) =
        call_json::<_, _, KvGetRes>(host, services::STORAGE, "kv_get", &request).await
    else {
        return (None, 0);
    };
    let prompt = response
        .value
        .and_then(|value| serde_json::from_value::<LastSent>(value).ok())
        .map(|entry| entry.prompt);
    (prompt, response.version)
}

pub(crate) fn state_key(session_id: &str) -> String {
    format!("last/{session_id}")
}

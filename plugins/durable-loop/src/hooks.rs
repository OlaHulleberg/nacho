use nacho_contracts::agent::{
    LoopCheckpoint, ModelNotices, PreModelMessage, PreModelPayload, PreTurnPayload, RunTurnReq,
    SystemPromptPayload,
};
use nacho_contracts::llm::{ChatMessage, ModelConfig};
use nacho_contracts::topics;
use serde_json::json;

use crate::attachments;
use crate::host::{Host, HostError, decode, encode};
use crate::store;

const BASE_SYSTEM_PROMPT: &str = "You are Nacho, an autonomous coding agent. Inspect the project \
with shell commands such as ls, find, grep, and rg before changing it, prefer edit_file for surgical \
changes, and use available tools to verify your work. Use normal git and gh CLI commands through \
run_command for repository operations. When a file is the requested deliverable, use attach_file \
if available before your final reply. A path in chat is not a download. Do not attach secrets or \
routine source edits.";

pub(crate) async fn build_system_prompt<H: Host>(
    host: &H,
    session_id: &str,
) -> Result<String, HostError> {
    let initial = SystemPromptPayload {
        session_id: session_id.to_owned(),
        base: BASE_SYSTEM_PROMPT.to_owned(),
        sections: Vec::new(),
    };
    let resolved = emit_system_prompt(host, initial).await?;
    Ok(compose_system_prompt(resolved))
}

pub(crate) async fn inject_system_prompt<H: Host>(
    host: &H,
    checkpoint: &mut LoopCheckpoint,
) -> Result<(), HostError> {
    let content = build_system_prompt(host, &checkpoint.session_id).await?;
    checkpoint.messages.insert(
        0,
        ChatMessage {
            role: "system".to_owned(),
            content,
            audio: Vec::new(),
            images: Vec::new(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        },
    );
    Ok(())
}

async fn emit_system_prompt<H: Host>(
    host: &H,
    initial: SystemPromptPayload,
) -> Result<SystemPromptPayload, HostError> {
    let payload = encode(&initial)?;
    match host.emit(topics::AGENT_SYSTEM_PROMPT, payload).await {
        Ok(value) => serde_json::from_value(value)
            .map_err(|error| HostError::new("deserialize", error.to_string())),
        Err(error) => Err(error),
    }
}

fn compose_system_prompt(mut payload: SystemPromptPayload) -> String {
    payload.sections.sort_by_key(|section| section.priority);
    let mut parts = Vec::new();
    let base = payload.base.trim();
    if !base.is_empty() {
        parts.push(base.to_owned());
    }
    for section in payload.sections {
        let text = section.content.trim();
        if !text.is_empty() {
            parts.push(text.to_owned());
        }
    }
    parts.join("\n\n")
}

pub(crate) enum TurnAdmission {
    Admit {
        model_config: ModelConfig,
        external_service: Option<String>,
    },
    Deny(String),
}

pub(crate) async fn emit_pre_turn<H: Host>(
    host: &H,
    request: &RunTurnReq,
    turn_id: u64,
) -> Result<TurnAdmission, HostError> {
    let initial = PreTurnPayload {
        session_id: request.session_id.clone(),
        turn_id,
        model_config: request.model_config.clone(),
        external_loop_service: None,
        abort_reason: None,
    };
    let value = host.emit(topics::AGENT_PRE_TURN, encode(&initial)?).await?;
    let resolved: PreTurnPayload = decode(value)?;
    if let Some(reason) = non_empty(resolved.abort_reason) {
        return Ok(TurnAdmission::Deny(reason));
    }
    Ok(TurnAdmission::Admit {
        model_config: resolved.model_config,
        external_service: non_empty(resolved.external_loop_service),
    })
}

fn non_empty(value: Option<String>) -> Option<String> {
    value
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
}

pub(crate) async fn collect_pre_model<H: Host>(
    host: &H,
    checkpoint: &LoopCheckpoint,
) -> Result<Vec<PreModelMessage>, HostError> {
    let mut drained = store::drain_steer(host, &checkpoint.session_id).await?;
    drained.extend(crate::followups::steering::take_local(host, &checkpoint.session_id).await?);
    let initial = PreModelPayload {
        session_id: checkpoint.session_id.clone(),
        turn_id: checkpoint.turn_id,
        step: checkpoint.step,
        messages: drained,
    };
    let resolved = emit_pre_model(host, initial).await;
    Ok(resolved
        .messages
        .into_iter()
        .filter(|msg| {
            !msg.content.trim().is_empty() || !msg.images.is_empty() || !msg.audio.is_empty() || !msg.attachments.is_empty()
        })
        .collect())
}

async fn emit_pre_model<H: Host>(host: &H, initial: PreModelPayload) -> PreModelPayload {
    let Ok(payload) = encode(&initial) else {
        return initial;
    };
    match host.emit(topics::AGENT_PRE_MODEL, payload).await {
        Ok(value) => serde_json::from_value(value).unwrap_or(initial),
        Err(_) => initial,
    }
}

pub(crate) async fn commit_pre_model<H: Host>(
    host: &H,
    checkpoint: &mut LoopCheckpoint,
    messages: Vec<PreModelMessage>,
) -> Result<(), HostError> {
    if messages.is_empty() {
        return Ok(());
    }
    for mut msg in messages {
        let suffix = attachments::resolve(
            host,
            &checkpoint.session_id,
            &msg.attachments,
            checkpoint.supports_vision.unwrap_or(true),
            &mut msg.images,
        )
        .await?;
        let content = attachments::append_attachment_suffix(&msg.content, &suffix);
        let (kind, mut payload) = if msg.visible {
            let user = attachments::user_payload(&msg.content, &msg.images, &msg.audio, &msg.attachments);
            ("user_message", user)
        } else {
            let context = attachments::user_payload(&content, &msg.images, &msg.audio, &[]);
            ("context_message", context)
        };
        if let Some(source) = &msg.automation {
            payload["automation"] = json!(source);
        }
        store::append(host, &checkpoint.session_id, kind, payload).await?;
        if !msg.visible && msg.expire_on_compact {
            checkpoint
                .drop_on_compaction_indices
                .push(checkpoint.messages.len());
        }
        checkpoint.messages.push(ChatMessage {
            role: "user".to_owned(),
            content,
            audio: msg.audio,
            images: msg.images,
            tool_calls: Vec::new(),
            tool_call_id: None,
        });
    }
    checkpoint.pre_model_step = Some(checkpoint.step);
    store::save(host, checkpoint).await
}

pub(crate) async fn append_model_notices(host: &impl Host, session_id: &str, text: &mut String) {
    let input = json!({ "session_id": session_id });
    let Ok(result) = host.emit(topics::AGENT_MODEL_NOTICES, input).await else {
        return;
    };
    let Ok(payload) = decode::<ModelNotices>(result) else {
        return;
    };
    for notice in payload.notices {
        if !text.ends_with(&notice) {
            text.push_str("\n\n");
            text.push_str(&notice);
        }
    }
}

pub(crate) async fn messages_for_model(host: &impl Host, checkpoint: &LoopCheckpoint) -> Vec<ChatMessage> {
    let mut messages = checkpoint.messages.clone();
    for message in &mut messages {
        if checkpoint.supports_vision == Some(false) {
            message.content = text_without_images(&message.content, message.images.len());
            message.images.clear();
        }
        if checkpoint.supports_audio == Some(false) && !message.audio.is_empty() {
            message.content = format!("{} [audio omitted]", message.content).trim().to_owned();
            message.audio.clear();
        }
    }
    if let Some(last) = messages.last_mut() {
        append_model_notices(host, &checkpoint.session_id, &mut last.content).await;
    }
    messages
}

pub(crate) fn text_without_images(text: &str, count: usize) -> String {
    let marker = match count {
        0 => return text.to_owned(),
        1 => "[image omitted]",
        _ => "[images omitted]",
    };
    if text.trim().is_empty() {
        marker.to_owned()
    } else {
        format!("{text}\n{marker}")
    }
}

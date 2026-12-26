use nacho_contracts::acp_remote::AcpProxyTurnReq;
use nacho_contracts::llm::{ChatMessage, CompleteReq, CompleteRes, PermissionMode};
use serde_json::Value;

use super::selected_turn_model;
use crate::auth::{PROXY_JSON_TIMEOUT_MS, post_proxy_json_on_endpoint};
use crate::grant::{self, Grant};
use crate::host::{Host, HostError, encode};

pub(super) fn harness_id(provider: &str) -> Result<&str, HostError> {
    provider.strip_prefix("acp:")
        .or_else(|| provider.strip_prefix("acp_"))
        .filter(|id| !id.is_empty())
        .ok_or_else(|| HostError::new("acp_harness", "Missing harness identifier"))
}

pub(super) async fn complete<H: Host>(host: &H, request: CompleteReq) -> Result<Value, HostError> {
    let id = harness_id(&request.config.provider)?;
    let (system_prompt, prompt) = prompts(request.messages)?;
    let mut grant = grant::acquire_warm(host, id).await?;
    let result = submit(host, &mut grant, request.config, system_prompt, prompt).await;
    grant::release(host, grant.ticket).await;
    result.map_err(|err| grant::redact(&grant.endpoint, err))
}

fn prompts(messages: Vec<ChatMessage>) -> Result<(Option<String>, String), HostError> {
    let mut system = Vec::new();
    let mut conversation = Vec::new();
    for msg in messages {
        if !msg.audio.is_empty() || !msg.images.is_empty() || !msg.tool_calls.is_empty() || msg.tool_call_id.is_some() {
            return Err(HostError::new("invalid_input", "Expected text messages"));
        }
        match msg.role.as_str() {
            "system" | "developer" => system.push(msg.content),
            "user" | "assistant" => conversation.push((msg.role, msg.content)),
            _ => return Err(HostError::new("invalid_input", "Unsupported message role")),
        }
    }
    let prompt = match conversation.as_slice() {
        [(_, content)] => content.clone(),
        _ => conversation
            .into_iter()
            .map(|(role, text)| format!("{role}: {text}"))
            .collect::<Vec<_>>()
            .join("\n\n"),
    };
    if prompt.trim().is_empty() {
        return Err(HostError::new("invalid_input", "Missing text prompt"));
    }
    Ok(((!system.is_empty()).then(|| system.join("\n\n")), prompt))
}

async fn submit<H: Host>(
    host: &H,
    grant: &mut Grant,
    config: nacho_contracts::llm::ModelConfig,
    system_prompt: Option<String>,
    prompt: String,
) -> Result<Value, HostError> {
    let mut harness = grant
        .harness
        .take()
        .filter(|h| h.enabled && h.launch.agent_only.is_none())
        .ok_or_else(|| HostError::new("acp_harness", "Harness unavailable"))?;
    harness.disable_default_tools = true;
    let catalog = grant.catalog.take().unwrap_or_default();
    let req = AcpProxyTurnReq {
        question_mode: Default::default(),
        ephemeral: true,
        fresh: true,
        session_id: String::new(),
        turn_id: 0,
        external_session_id: None,
        mcp: None,
        permission_mode: PermissionMode::Supervised,
        model: selected_turn_model(&harness, &config.model),
        service_tier: crate::models::selected_tier(Some(&catalog), &config),
        reasoning_effort: config.reasoning_effort,
        reasoning_effort_value: config.reasoning_effort_value,
        mode_config_id: catalog
            .mode_config_id
            .or_else(|| harness.launch.mode_config_id.clone()),
        model_config_id: catalog.model_config_id,
        thought_config_id: catalog.thought_config_id,
        available_modes: catalog.available_modes,
        harness,
        system_prompt,
        prompt,
        audio: Vec::new(),
        images: Vec::new(),
        idle_timeout_secs: grant.config().idle_timeout_secs,
    };
    let response: CompleteRes = post_proxy_json_on_endpoint(
        host,
        &grant.endpoint,
        "/v1/complete",
        &req,
        Some(PROXY_JSON_TIMEOUT_MS),
    )
    .await?;
    encode(&response)
}

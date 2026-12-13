use nacho_contracts::llm::{CompleteReq, CompleteRes};
use nacho_contracts::providers::{ProviderPreset, ProviderStateRes};
use nacho_contracts::services;
use serde_json::Value;

use crate::anthropic;
use crate::codec;
use crate::fault::Fault;
use crate::gemini;
use crate::mock;
use crate::openai;
use crate::transport::Transport;

pub async fn handle<T: Transport + Sync>(
    transport: &T,
    method: &str,
    body: &[u8],
) -> Result<Value, Fault> {
    match method {
        "complete" => complete(transport, codec::decode(body)?).await,
        other => Err(Fault::new(
            "unknown_method",
            format!("unsupported method llm.{other}"),
        )),
    }
}

async fn complete<T: Transport + Sync>(
    transport: &T,
    mut request: CompleteReq,
) -> Result<Value, Fault> {
    let provider = request.config.provider.clone();
    let response = match provider.as_str() {
        "anthropic" => anthropic::complete(transport, &request).await?,
        "gemini" => gemini::complete(transport, &request).await?,
        "openai-compatible" | "openai" | "deepseek" | "openrouter" | "ollama" | "groq" => {
            openai::complete(transport, &request).await?
        }
        "mock" => mock::complete(&request),
        other => registered(transport, &mut request, other).await?,
    };
    codec::encode(&response)
}

async fn registered<T: Transport + Sync>(
    transport: &T,
    request: &mut CompleteReq,
    provider: &str,
) -> Result<CompleteRes, Fault> {
    if provider.starts_with("service.") && provider != services::LLM {
        return complete_via_service(transport, provider, request).await;
    }
    if let Some(preset) = find_preset(transport, provider).await {
        if request.config.base_url.is_none() && !preset.default_base_url.trim().is_empty() {
            request.config.base_url = Some(preset.default_base_url);
        }
        request.config.provider = preset.protocol;
        return dispatch_protocol(transport, request, &preset.service).await;
    }
    Err(Fault::new(
        "unknown_provider",
        format!("unsupported provider {provider}"),
    ))
}

async fn find_preset<T: Transport + Sync>(
    transport: &T,
    provider: &str,
) -> Option<ProviderPreset> {
    let value = transport
        .call(services::PROVIDERS, "get_state", &Value::Null)
        .await
        .ok()?;
    let state: ProviderStateRes = serde_json::from_value(value).ok()?;
    state
        .providers
        .into_iter()
        .find(|preset| {
            preset.id == provider
                || preset.protocol == provider
                || preset.service == provider
                || preset.plugin_id == provider
        })
}

async fn complete_via_service<T: Transport + Sync>(
    transport: &T,
    service: &str,
    request: &CompleteReq,
) -> Result<CompleteRes, Fault> {
    let input = codec::encode(request)?;
    let value = transport.call(service, "complete", &input).await?;
    Ok(serde_json::from_value(value)?)
}

async fn dispatch_protocol<T: Transport + Sync>(
    transport: &T,
    request: &CompleteReq,
    service: &str,
) -> Result<CompleteRes, Fault> {
    match request.config.provider.as_str() {
        "anthropic" => anthropic::complete(transport, request).await,
        "gemini" => gemini::complete(transport, request).await,
        "openai-compatible" => openai::complete(transport, request).await,
        _ if service.starts_with("service.") && service != services::LLM => {
            complete_via_service(transport, service, request).await
        }
        other => Err(Fault::new(
            "unknown_provider",
            format!("unsupported provider protocol {other}"),
        )),
    }
}
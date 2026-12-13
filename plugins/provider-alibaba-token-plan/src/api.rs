use nacho_contracts::llm::{CompleteReq, CompleteRes};
use nacho_contracts::providers::RegisterProviderReq;
use nacho_contracts::services;
use serde_json::Value;

use crate::host::{Host, HostError, decode, encode};
use crate::manifest::SERVICE;
use crate::preset;

pub(crate) async fn mount<H: Host>(host: &H) -> Result<(), HostError> {
    register(host, preset::preset()).await
}

pub(crate) async fn unmount<H: Host>(host: &H) -> Result<(), HostError> {
    let request = serde_json::json!({ "id": preset::preset().id });
    let _ = host
        .call(services::PROVIDERS, "unregister_provider", request)
        .await?;
    Ok(())
}

pub(crate) async fn dispatch<H: Host>(
    host: &H,
    service: &str,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    if service != SERVICE {
        return Err(unknown(service, method));
    }
    match method {
        "list_models" => Ok(serde_json::json!({ "models": preset::preset().models })),
        "complete" => complete(host, decode(input)?).await,
        _ => Err(unknown(service, method)),
    }
}

async fn register<H: Host>(
    host: &H,
    preset: nacho_contracts::providers::ProviderPreset,
) -> Result<(), HostError> {
    let request = RegisterProviderReq { preset };
    let _ = host
        .call(services::PROVIDERS, "register_provider", encode(&request)?)
        .await?;
    Ok(())
}

async fn complete<H: Host>(host: &H, mut request: CompleteReq) -> Result<Value, HostError> {
    let preset = preset::preset();
    request.config.provider = preset.protocol;
    if request.config.base_url.is_none() {
        request.config.base_url = Some(preset.default_base_url);
    }
    let value = host
        .call(services::LLM, "complete", encode(&request)?)
        .await?;
    let response: CompleteRes = decode(value)?;
    encode(&response)
}

fn unknown(service: &str, method: &str) -> HostError {
    HostError::new(
        "unknown_method",
        format!("unsupported call {service}.{method}"),
    )
}

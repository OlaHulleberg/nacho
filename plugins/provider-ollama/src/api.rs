use std::collections::BTreeMap;

use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::llm::{CompleteReq, CompleteRes};
use nacho_contracts::providers::RegisterProviderReq;
use nacho_contracts::services;
use serde_json::Value;

use crate::host::{Host, HostError, decode, encode};
use crate::manifest::SERVICE;
use crate::preset;

const TAGS_URL: &str = "http://127.0.0.1:11434/api/tags";

pub(crate) async fn mount<H: Host>(host: &H) -> Result<(), HostError> {
    let mut preset = preset::preset();
    let (models, running) = live_models(host, preset.models).await;
    preset.models = models;
    preset.key_source = if running {
        nacho_contracts::providers::KeySource::NotRequired
    } else {
        nacho_contracts::providers::KeySource::Missing
    };
    register(host, preset).await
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
        "complete" => complete(host, decode(input)?).await,
        _ => Err(unknown(service, method)),
    }
}

async fn live_models<H: Host>(host: &H, base: Vec<String>) -> (Vec<String>, bool) {
    let discovered = probe_ollama_tags(host).await;
    let running = !discovered.is_empty();
    let mut models = base;
    for model in discovered {
        let model = model.trim().to_owned();
        if !model.is_empty() && !models.iter().any(|known| known == &model) {
            models.push(model);
        }
    }
    (models, running)
}

async fn probe_ollama_tags<H: Host>(host: &H) -> Vec<String> {
    let req = HttpRequest {
        method: "GET".to_owned(),
        url: TAGS_URL.to_owned(),
        headers: BTreeMap::new(),
        body: None,
    };
    let Ok(encoded) = encode(&req) else {
        return Vec::new();
    };
    let Ok(raw) = host.call(services::HTTP, "request", encoded).await else {
        return Vec::new();
    };
    let Ok(resp) = serde_json::from_value::<HttpResponse>(raw) else {
        return Vec::new();
    };
    if !(200..300).contains(&resp.status) {
        return Vec::new();
    }
    parse_ollama_tags(&resp.body)
}

pub(crate) fn parse_ollama_tags(body: &str) -> Vec<String> {
    let Ok(value) = serde_json::from_str::<Value>(body) else {
        return Vec::new();
    };
    value
        .get("models")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.get("name").and_then(Value::as_str).map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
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

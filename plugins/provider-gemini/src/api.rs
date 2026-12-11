use std::collections::BTreeMap;

use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::llm::{CompleteReq, CompleteRes, ReasoningEffort};
use nacho_contracts::providers::RegisterProviderReq;
use nacho_contracts::services;
use serde_json::{Value, json};

use crate::host::{Host, HostError, decode, encode};
use crate::manifest::SERVICE;
use crate::preset;

pub(crate) async fn mount<H: Host>(host: &H) -> Result<(), HostError> {
    register(host, preset::preset()).await
}

pub(crate) async fn unmount<H: Host>(host: &H) -> Result<(), HostError> {
    let request = json!({ "id": preset::preset().id });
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
        "list_models" => list_models(host, input).await,
        _ => Err(unknown(service, method)),
    }
}

async fn list_models<H: Host>(host: &H, input: Value) -> Result<Value, HostError> {
    let Some(api_key) = input
        .get("api_key")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(json!({ "models": [] }));
    };
    let base = input
        .get("base_url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("https://generativelanguage.googleapis.com/v1beta");
    let url = format!("{}/models?key={api_key}", base.trim_end_matches('/'));
    let req = HttpRequest {
        method: "GET".to_owned(),
        url,
        headers: BTreeMap::new(),
        body: None,
        timeout_ms: None,
    };
    let Ok(raw) = host.call(services::HTTP, "request", encode(&req)?).await else {
        return Ok(json!({ "models": [] }));
    };
    let Ok(resp) = serde_json::from_value::<HttpResponse>(raw) else {
        return Ok(json!({ "models": [] }));
    };
    if !(200..300).contains(&resp.status) {
        return Ok(json!({ "models": [] }));
    }
    Ok(parse_gemini_models(&resp.body))
}

fn parse_gemini_models(body: &str) -> Value {
    let Ok(parsed) = serde_json::from_str::<Value>(body) else {
        return json!({ "models": [] });
    };
    let Some(items) = parsed.get("models").and_then(Value::as_array) else {
        return json!({ "models": [] });
    };
    let mut ids = Vec::new();
    let mut reasoning_levels = BTreeMap::new();
    let mut vision = BTreeMap::new();
    for entry in items.iter().filter(|e| supports_generate_content(e)) {
        let Some(name) = entry.get("name").and_then(Value::as_str) else {
            continue;
        };
        let id = name.strip_prefix("models/").unwrap_or(name).to_owned();
        if !id.contains("gemini") {
            continue;
        }
        let levels = match entry.get("thinking").and_then(Value::as_bool) {
            Some(true) => {
                let inferred = preset::reasoning_levels_for(&id);
                if inferred.is_empty() {
                    vec![
                        ReasoningEffort::Off,
                        ReasoningEffort::Low,
                        ReasoningEffort::Medium,
                        ReasoningEffort::High,
                    ]
                } else {
                    inferred
                }
            }
            Some(false) => Vec::new(),
            None => preset::reasoning_levels_for(&id),
        };
        reasoning_levels.insert(id.clone(), levels);
        vision.insert(id.clone(), true);
        ids.push(id);
    }
    ids.sort();
    ids.dedup();
    json!({
        "models": ids,
        "reasoning_levels": reasoning_levels,
        "vision": vision
    })
}

fn supports_generate_content(entry: &Value) -> bool {
    entry
        .get("supportedGenerationMethods")
        .and_then(Value::as_array)
        .is_some_and(|methods| {
            methods
                .iter()
                .any(|method| method.as_str() == Some("generateContent"))
        })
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

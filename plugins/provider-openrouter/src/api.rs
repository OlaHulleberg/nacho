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
    let base = input
        .get("base_url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("https://openrouter.ai/api/v1");
    let url = format!("{}/models", base.trim_end_matches('/'));
    let mut headers = BTreeMap::new();
    headers.insert("accept".to_owned(), "application/json".to_owned());
    if let Some(key) = input
        .get("api_key")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        headers.insert("authorization".to_owned(), format!("Bearer {key}"));
    }
    let req = HttpRequest {
        method: "GET".to_owned(),
        url,
        headers,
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
    Ok(parse_openrouter_models(&resp.body))
}

fn parse_openrouter_models(body: &str) -> Value {
    let Ok(parsed) = serde_json::from_str::<Value>(body) else {
        return json!({ "models": [] });
    };
    let Some(items) = parsed.get("data").and_then(Value::as_array) else {
        return json!({ "models": [] });
    };
    let mut ids = Vec::new();
    let mut reasoning_levels = BTreeMap::new();
    let mut vision = BTreeMap::new();
    for entry in items {
        let Some(id) = entry
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty() && !id.ends_with(":batch"))
        else {
            continue;
        };
        if let Some(levels) = extract_reasoning(entry) {
            reasoning_levels.insert(id.to_owned(), levels);
        }
        if let Some(has_image) = extract_vision(entry) {
            vision.insert(id.to_owned(), has_image);
        }
        ids.push(id.to_owned());
    }
    ids.sort_by(|left, right| {
        family_rank(left)
            .cmp(&family_rank(right))
            .then_with(|| left.cmp(right))
    });
    ids.dedup();
    json!({
        "models": ids,
        "reasoning_levels": reasoning_levels,
        "vision": vision
    })
}

fn extract_reasoning(entry: &Value) -> Option<Vec<ReasoningEffort>> {
    let params = entry.get("supported_parameters")?.as_array()?;
    let has_reasoning = params.iter().any(|p| {
        matches!(
            p.as_str(),
            Some("reasoning" | "include_reasoning" | "reasoning_effort")
        )
    });
    if has_reasoning {
        Some(vec![
            ReasoningEffort::Off,
            ReasoningEffort::Low,
            ReasoningEffort::Medium,
            ReasoningEffort::High,
            ReasoningEffort::Extra,
        ])
    } else {
        Some(Vec::new())
    }
}

fn extract_vision(entry: &Value) -> Option<bool> {
    let arch = entry.get("architecture")?;
    if let Some(mods) = arch.get("input_modalities").and_then(Value::as_array) {
        return Some(mods.iter().any(|m| m.as_str() == Some("image")));
    }
    let mod_str = arch.get("modality").and_then(Value::as_str)?;
    let input_part = mod_str.split("->").next().unwrap_or(mod_str);
    Some(input_part.contains("image"))
}

fn family_rank(id: &str) -> u8 {
    if id.starts_with("anthropic/") {
        0
    } else if id.starts_with("openai/") {
        1
    } else if id.starts_with("google/") {
        2
    } else if id.starts_with("deepseek/") {
        3
    } else if id.starts_with("x-ai/") {
        4
    } else if id.starts_with("qwen/") {
        5
    } else if id.starts_with("mistralai/") {
        6
    } else if id.starts_with("meta-llama/") {
        7
    } else {
        8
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

use std::collections::BTreeMap;

use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::providers::ProviderPreset;
use nacho_contracts::services;
use serde_json::{Value, json};

use crate::host::{Host, call_json};
use crate::presets;
use crate::store::ProviderConfig;

pub(crate) async fn fetch_live_models<H: Host>(
    host: &H,
    preset: &ProviderPreset,
    config: &ProviderConfig,
) -> Option<Vec<String>> {
    let base = effective_base_url(preset, config);
    let key = presets::stored_key(Some(config));
    if let Some(custom) = try_plugin_list_models(host, preset, &base, key).await {
        return Some(custom);
    }
    if preset.id == "ollama" {
        return fetch_ollama_models(host, &base).await;
    }
    if preset.protocol == "anthropic" {
        return fetch_anthropic_models(host, &base, key?).await;
    }
    if preset.protocol == "gemini" {
        return fetch_gemini_models(host, &base, key?).await;
    }
    let is_openrouter = preset.id == "openrouter" || base.contains("openrouter.ai");
    if !is_openrouter && preset.requires_key && key.is_none() {
        return None;
    }
    fetch_openai_models(host, &base, key, &preset.id, is_openrouter).await
}

async fn try_plugin_list_models<H: Host>(
    host: &H,
    preset: &ProviderPreset,
    base_url: &str,
    api_key: Option<&str>,
) -> Option<Vec<String>> {
    if preset.service.trim().is_empty() {
        return None;
    }
    let req = json!({ "base_url": base_url, "api_key": api_key });
    let val = host.call(&preset.service, "list_models", req).await.ok()?;
    let models = extract_string_array(val.get("models")?);
    if models.is_empty() {
        None
    } else {
        Some(models)
    }
}

async fn fetch_openai_models<H: Host>(
    host: &H,
    base_url: &str,
    api_key: Option<&str>,
    provider_id: &str,
    is_openrouter: bool,
) -> Option<Vec<String>> {
    let url = format!("{}/models", base_url.trim_end_matches('/'));
    let mut headers = BTreeMap::new();
    headers.insert("accept".to_owned(), "application/json".to_owned());
    if let Some(key) = api_key {
        headers.insert("authorization".to_owned(), format!("Bearer {key}"));
    }
    let resp = http_get(host, &url, headers).await?;
    let json: Value = serde_json::from_str(&resp.body).ok()?;
    let mut ids = extract_data_ids(&json);
    if provider_id == "openai" {
        ids.retain(|id| is_openai_chat_model(id));
    }
    if is_openrouter {
        ids.retain(|id| !id.ends_with(":batch"));
        sort_openrouter_models(&mut ids);
    } else {
        ids.sort();
        ids.dedup();
    }
    if ids.is_empty() { None } else { Some(ids) }
}

async fn fetch_anthropic_models<H: Host>(
    host: &H,
    base_url: &str,
    api_key: &str,
) -> Option<Vec<String>> {
    let url = format!("{}/models", base_url.trim_end_matches('/'));
    let mut headers = BTreeMap::new();
    headers.insert("x-api-key".to_owned(), api_key.to_owned());
    headers.insert("anthropic-version".to_owned(), "2023-06-01".to_owned());
    let resp = http_get(host, &url, headers).await?;
    let json: Value = serde_json::from_str(&resp.body).ok()?;
    let mut ids = extract_data_ids(&json);
    ids.dedup();
    if ids.is_empty() { None } else { Some(ids) }
}

async fn fetch_gemini_models<H: Host>(
    host: &H,
    base_url: &str,
    api_key: &str,
) -> Option<Vec<String>> {
    let url = format!("{}/models?key={api_key}", base_url.trim_end_matches('/'));
    let resp = http_get(host, &url, BTreeMap::new()).await?;
    let json: Value = serde_json::from_str(&resp.body).ok()?;
    let items = json.get("models")?.as_array()?;
    let mut ids: Vec<String> = items
        .iter()
        .filter(|entry| supports_generate_content(entry))
        .filter_map(|entry| entry.get("name").and_then(Value::as_str))
        .map(|name| name.strip_prefix("models/").unwrap_or(name).to_owned())
        .filter(|id| id.contains("gemini"))
        .collect();
    ids.sort();
    ids.dedup();
    if ids.is_empty() { None } else { Some(ids) }
}

async fn fetch_ollama_models<H: Host>(host: &H, base_url: &str) -> Option<Vec<String>> {
    let root = base_url.trim_end_matches('/').trim_end_matches("/v1");
    let url = format!("{root}/api/tags");
    let resp = http_get(host, &url, BTreeMap::new()).await?;
    let json: Value = serde_json::from_str(&resp.body).ok()?;
    let items = json.get("models")?.as_array()?;
    let mut ids: Vec<String> = items
        .iter()
        .filter_map(|entry| entry.get("name").and_then(Value::as_str))
        .map(str::to_owned)
        .collect();
    ids.sort();
    ids.dedup();
    if ids.is_empty() { None } else { Some(ids) }
}

async fn http_get<H: Host>(
    host: &H,
    url: &str,
    headers: BTreeMap<String, String>,
) -> Option<HttpResponse> {
    let req = HttpRequest {
        method: "GET".to_owned(),
        url: url.to_owned(),
        headers,
        body: None,
    };
    let resp: HttpResponse = call_json(host, services::HTTP, "request", &req)
        .await
        .ok()?;
    if (200..300).contains(&resp.status) {
        Some(resp)
    } else {
        None
    }
}

fn effective_base_url(preset: &ProviderPreset, config: &ProviderConfig) -> String {
    config
        .base_url
        .as_deref()
        .and_then(|value| presets::non_empty(Some(value)))
        .unwrap_or_else(|| preset.default_base_url.clone())
}

fn extract_data_ids(json: &Value) -> Vec<String> {
    json.get("data")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|entry| entry.get("id").and_then(Value::as_str))
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn extract_string_array(val: &Value) -> Vec<String> {
    val.as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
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

fn is_openai_chat_model(id: &str) -> bool {
    let lower = id.to_ascii_lowercase();
    let allowed = lower.starts_with("gpt-")
        || lower.starts_with("o1")
        || lower.starts_with("o3")
        || lower.starts_with("o4")
        || lower.starts_with("chatgpt-");
    let excluded = lower.contains("audio")
        || lower.contains("realtime")
        || lower.contains("transcribe")
        || lower.contains("tts")
        || lower.contains("image")
        || lower.contains("search");
    allowed && !excluded
}

fn sort_openrouter_models(ids: &mut Vec<String>) {
    ids.sort_by(|left, right| {
        openrouter_rank(left)
            .cmp(&openrouter_rank(right))
            .then_with(|| left.cmp(right))
    });
    ids.dedup();
}

fn openrouter_rank(id: &str) -> u8 {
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

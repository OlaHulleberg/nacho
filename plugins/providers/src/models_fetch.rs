use std::collections::BTreeMap;

use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::llm::ReasoningEffort;
use nacho_contracts::providers::ProviderPreset;
use nacho_contracts::services;
use serde_json::{Value, json};

use crate::host::{Host, call_json};
use crate::presets;
use crate::reasoning;
use crate::store::ProviderConfig;

pub(crate) struct FetchedModels {
    pub models: Vec<String>,
    pub reasoning: BTreeMap<String, Vec<ReasoningEffort>>,
    pub vision: BTreeMap<String, bool>,
}

pub(crate) async fn fetch_live_models<H: Host>(
    host: &H,
    preset: &ProviderPreset,
    config: &ProviderConfig,
) -> Option<FetchedModels> {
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
) -> Option<FetchedModels> {
    if preset.service.trim().is_empty() {
        return None;
    }
    let req = json!({ "base_url": base_url, "api_key": api_key });
    let val = host.call(&preset.service, "list_models", req).await.ok()?;
    let models = extract_string_array(val.get("models")?);
    if models.is_empty() {
        return None;
    }
    let reasoning = val
        .get("reasoning_levels")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    let vision = val
        .get("vision")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    Some(FetchedModels {
        models,
        reasoning,
        vision,
    })
}

async fn fetch_openai_models<H: Host>(
    host: &H,
    base_url: &str,
    api_key: Option<&str>,
    provider_id: &str,
    is_openrouter: bool,
) -> Option<FetchedModels> {
    let url = format!("{}/models", base_url.trim_end_matches('/'));
    let mut headers = BTreeMap::new();
    headers.insert("accept".to_owned(), "application/json".to_owned());
    if let Some(key) = api_key {
        headers.insert("authorization".to_owned(), format!("Bearer {key}"));
    }
    let resp = http_get(host, &url, headers).await?;
    let json: Value = serde_json::from_str(&resp.body).ok()?;
    let mut ids = extract_data_ids(&json);
    let (reasoning, vision) = if is_openrouter {
        (
            extract_openrouter_reasoning(&json),
            extract_openrouter_vision(&json),
        )
    } else {
        (BTreeMap::new(), BTreeMap::new())
    };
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
    if ids.is_empty() {
        None
    } else {
        Some(FetchedModels {
            models: ids,
            reasoning,
            vision,
        })
    }
}

async fn fetch_anthropic_models<H: Host>(
    host: &H,
    base_url: &str,
    api_key: &str,
) -> Option<FetchedModels> {
    let url = format!("{}/models", base_url.trim_end_matches('/'));
    let mut headers = BTreeMap::new();
    headers.insert("x-api-key".to_owned(), api_key.to_owned());
    headers.insert("anthropic-version".to_owned(), "2023-06-01".to_owned());
    let resp = http_get(host, &url, headers).await?;
    let json: Value = serde_json::from_str(&resp.body).ok()?;
    let mut ids = extract_data_ids(&json);
    ids.dedup();
    if ids.is_empty() {
        None
    } else {
        Some(FetchedModels {
            models: ids,
            reasoning: BTreeMap::new(),
            vision: BTreeMap::new(),
        })
    }
}

async fn fetch_gemini_models<H: Host>(
    host: &H,
    base_url: &str,
    api_key: &str,
) -> Option<FetchedModels> {
    let url = format!("{}/models?key={api_key}", base_url.trim_end_matches('/'));
    let resp = http_get(host, &url, BTreeMap::new()).await?;
    let json: Value = serde_json::from_str(&resp.body).ok()?;
    let items = json.get("models")?.as_array()?;
    let mut ids = Vec::new();
    let mut reasoning_map = BTreeMap::new();
    for entry in items.iter().filter(|entry| supports_generate_content(entry)) {
        let Some(name) = entry.get("name").and_then(Value::as_str) else {
            continue;
        };
        let id = name.strip_prefix("models/").unwrap_or(name).to_owned();
        if !id.contains("gemini") {
            continue;
        }
        if let Some(thinking) = entry.get("thinking").and_then(Value::as_bool) {
            let levels = if thinking {
                let inferred = reasoning::infer_levels(&id);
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
            } else {
                Vec::new()
            };
            reasoning_map.insert(id.clone(), levels);
        }
        ids.push(id);
    }
    ids.sort();
    ids.dedup();
    if ids.is_empty() {
        None
    } else {
        Some(FetchedModels {
            models: ids,
            reasoning: reasoning_map,
            vision: BTreeMap::new(),
        })
    }
}

async fn fetch_ollama_models<H: Host>(host: &H, base_url: &str) -> Option<FetchedModels> {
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
    if ids.is_empty() {
        None
    } else {
        Some(FetchedModels {
            models: ids,
            reasoning: BTreeMap::new(),
            vision: BTreeMap::new(),
        })
    }
}

fn extract_openrouter_reasoning(json: &Value) -> BTreeMap<String, Vec<ReasoningEffort>> {
    let mut map = BTreeMap::new();
    let Some(items) = json.get("data").and_then(Value::as_array) else {
        return map;
    };
    for entry in items {
        let Some(id) = entry.get("id").and_then(Value::as_str).map(str::trim) else {
            continue;
        };
        let Some(params) = entry.get("supported_parameters").and_then(Value::as_array) else {
            continue;
        };
        let has_reasoning = params.iter().any(|p| {
            matches!(
                p.as_str(),
                Some("reasoning" | "include_reasoning" | "reasoning_effort")
            )
        });
        let levels = if has_reasoning {
            let inferred = reasoning::infer_levels(id);
            if inferred.is_empty() {
                vec![
                    ReasoningEffort::Low,
                    ReasoningEffort::Medium,
                    ReasoningEffort::High,
                ]
            } else {
                inferred
            }
        } else {
            Vec::new()
        };
        map.insert(id.to_owned(), levels);
    }
    map
}

fn extract_openrouter_vision(json: &Value) -> BTreeMap<String, bool> {
    let mut map = BTreeMap::new();
    let Some(items) = json.get("data").and_then(Value::as_array) else {
        return map;
    };
    for entry in items {
        let Some(id) = entry.get("id").and_then(Value::as_str).map(str::trim) else {
            continue;
        };
        let Some(arch) = entry.get("architecture") else {
            continue;
        };
        if let Some(mods) = arch.get("input_modalities").and_then(Value::as_array) {
            let has_image = mods.iter().any(|m| m.as_str() == Some("image"));
            map.insert(id.to_owned(), has_image);
        } else if let Some(mod_str) = arch.get("modality").and_then(Value::as_str) {
            let input_part = mod_str.split("->").next().unwrap_or(mod_str);
            map.insert(id.to_owned(), input_part.contains("image"));
        }
    }
    map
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

use std::collections::BTreeMap;

use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::llm::ReasoningEffort;
use nacho_contracts::providers::ProviderPreset;
use nacho_contracts::services;
use serde_json::{Value, json};

use crate::host::{Host, call_json};
use crate::presets;
use crate::store::ProviderConfig;

pub(crate) struct FetchedModels {
    pub models: Vec<String>,
    pub labels: BTreeMap<String, String>,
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
    if base.trim().is_empty() || (preset.requires_key && key.is_none()) {
        return None;
    }
    fetch_generic_models(host, &base, key).await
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
    let req = json!({
        "provider_id": preset.id,
        "protocol": preset.protocol,
        "base_url": base_url,
        "api_key": api_key,
    });
    let val = host.call(&preset.service, "list_models", req).await.ok()?;
    let models = extract_string_array(val.get("models")?);
    if models.is_empty() {
        return None;
    }
    let labels = val
        .get("model_labels")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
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
        labels,
        reasoning,
        vision,
    })
}

async fn fetch_generic_models<H: Host>(
    host: &H,
    base_url: &str,
    api_key: Option<&str>,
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
    ids.sort();
    ids.dedup();
    if ids.is_empty() {
        None
    } else {
        Some(FetchedModels {
            models: ids,
            labels: BTreeMap::new(),
            reasoning: BTreeMap::new(),
            vision: BTreeMap::new(),
        })
    }
}

const MODELS_FETCH_TIMEOUT_MS: u64 = 15_000;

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
        timeout_ms: Some(MODELS_FETCH_TIMEOUT_MS),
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

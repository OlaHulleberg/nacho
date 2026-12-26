use std::collections::BTreeMap;

use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::llm::{ReasoningEffort, ReasoningOption};
use nacho_contracts::providers::ProviderPreset;
use nacho_contracts::services;
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_json, join_all};
use crate::presets;
use crate::store::ProviderConfig;

pub(crate) struct FetchedModels {
    pub models: Vec<String>,
    pub labels: BTreeMap<String, String>,
    pub reasoning: BTreeMap<String, Vec<ReasoningEffort>>,
    pub reasoning_options: BTreeMap<String, Vec<ReasoningOption>>,
    pub audio: BTreeMap<String, bool>,
    pub service_tiers: BTreeMap<String, Vec<nacho_contracts::providers::ServiceTier>>,
    pub vision: BTreeMap<String, bool>,
}

pub(crate) async fn fetch_live_models<H: Host>(
    host: &H,
    preset: &ProviderPreset,
    config: &ProviderConfig,
    force: bool,
) -> Option<FetchedModels> {
    let base = effective_base_url(preset, config);
    let key = presets::stored_key(Some(config));
    if let Some(custom) = try_plugin_list_models(host, preset, &base, key, force).await {
        return Some(custom);
    }
    fetch_generic_if_eligible(host, preset, &base, key).await
}

pub(crate) async fn fetch_service_batch<H: Host>(
    host: &H,
    service: &str,
    targets: &[(&ProviderPreset, &ProviderConfig)],
    force: bool,
) -> Vec<Option<FetchedModels>> {
    let items: Vec<Value> = targets
        .iter()
        .map(|(preset, config)| {
            let base = effective_base_url(preset, config);
            let key = presets::stored_key(Some(config));
            list_models_item_req(preset, &base, key)
        })
        .collect();
    let req = json!({
        "items": items,
        "force": force,
    });
    match host.call(service, "list_models_batch", req).await {
        Ok(val) => match val.get("items").and_then(Value::as_array) {
            Some(entries) => resolve_batch_entries(host, targets, entries).await,
            None => fetch_batch_individually(host, targets, force).await,
        },
        Err(err) if is_unsupported_method(&err) => {
            fetch_batch_individually(host, targets, force).await
        }
        Err(_) => (0..targets.len()).map(|_| None).collect(),
    }
}

async fn resolve_batch_entries<H: Host>(
    host: &H,
    targets: &[(&ProviderPreset, &ProviderConfig)],
    entries: &[Value],
) -> Vec<Option<FetchedModels>> {
    let mut results = Vec::with_capacity(targets.len());
    for (pos, (preset, config)) in targets.iter().enumerate() {
        let entry = match_batch_entry(entries, pos, &preset.id);
        let has_error = entry.is_some_and(has_entry_error);
        let parsed = entry
            .filter(|_| !has_error)
            .and_then(parse_list_models_value);
        if let Some(fetched) = parsed {
            results.push(Some(fetched));
        } else if has_error {
            results.push(None);
        } else {
            let base = effective_base_url(preset, config);
            let key = presets::stored_key(Some(config));
            results.push(fetch_generic_if_eligible(host, preset, &base, key).await);
        }
    }
    results
}

async fn fetch_batch_individually<H: Host>(
    host: &H,
    targets: &[(&ProviderPreset, &ProviderConfig)],
    force: bool,
) -> Vec<Option<FetchedModels>> {
    join_all(
        targets
            .iter()
            .map(|(preset, config)| fetch_live_models(host, preset, config, force))
            .collect(),
    )
    .await
}

fn match_batch_entry<'a>(
    entries: &'a [Value],
    pos: usize,
    provider_id: &str,
) -> Option<&'a Value> {
    if let Some(at_pos) = entries.get(pos) {
        let entry_id = at_pos.get("provider_id").and_then(Value::as_str);
        if entry_id.is_none() || entry_id == Some(provider_id) {
            return Some(at_pos);
        }
    }
    entries
        .iter()
        .find(|entry| entry.get("provider_id").and_then(Value::as_str) == Some(provider_id))
}

fn has_entry_error(entry: &Value) -> bool {
    entry
        .get("error")
        .and_then(Value::as_str)
        .is_some_and(|msg| !msg.trim().is_empty())
}

fn is_unsupported_method(error: &HostError) -> bool {
    matches!(
        error.code.as_str(),
        "unknown_method" | "unimplemented" | "unsupported" | "not_supported"
    ) || error.message.contains("unknown_method")
        || error.message.contains("unsupported call")
        || error.message.contains("unsupported method")
}

fn list_models_item_req(
    preset: &ProviderPreset,
    base_url: &str,
    api_key: Option<&str>,
) -> Value {
    json!({
        "provider_id": preset.id,
        "protocol": preset.protocol,
        "base_url": base_url,
        "api_key": api_key,
    })
}

async fn try_plugin_list_models<H: Host>(
    host: &H,
    preset: &ProviderPreset,
    base_url: &str,
    api_key: Option<&str>,
    force: bool,
) -> Option<FetchedModels> {
    if preset.service.trim().is_empty() {
        return None;
    }
    let mut req = list_models_item_req(preset, base_url, api_key);
    if let Some(obj) = req.as_object_mut() {
        obj.insert("force".to_owned(), json!(force));
    }
    let val = host.call(&preset.service, "list_models", req).await.ok()?;
    parse_list_models_value(&val)
}

fn parse_list_models_value(val: &Value) -> Option<FetchedModels> {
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
    let reasoning_options = val
        .get("reasoning_options")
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
        reasoning_options,
        service_tiers: val.get("service_tiers")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default(),
        audio: val.get("audio").and_then(|v| serde_json::from_value(v.clone()).ok()).unwrap_or_default(),
        vision,
    })
}

async fn fetch_generic_if_eligible<H: Host>(
    host: &H,
    preset: &ProviderPreset,
    base_url: &str,
    api_key: Option<&str>,
) -> Option<FetchedModels> {
    if base_url.trim().is_empty() || (preset.requires_key && api_key.is_none()) {
        return None;
    }
    fetch_generic_models(host, base_url, api_key).await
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
            reasoning_options: BTreeMap::new(),
            audio: BTreeMap::new(),
            service_tiers: BTreeMap::new(),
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

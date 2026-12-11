use std::collections::BTreeMap;

use nacho_contracts::acp_remote::{
    AcpDiscoveredCatalog, AcpHarnessAuthReq, AcpHarnessProfile, AcpHostEndpoint, AcpProxyModelsReq,
};
use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::services;
use serde_json::{Value, json};

use crate::api::{
    append_url_path, emit_updated, find_harness, harness_provider_id, load_config,
    resolve_active_endpoint, sync_provider_preset,
};
use crate::host::{Host, HostError, call_json, call_void, encode};
use crate::manifest::NAMESPACE;
use crate::store;

const MODELS_CACHE_KEY: &str = "discovered_models";

type ModelsCacheMap = BTreeMap<String, AcpDiscoveredCatalog>;

fn cache_key(host_id: &str, harness_id: &str) -> String {
    format!("{host_id}:{harness_id}")
}

pub(crate) async fn load_cached_for_host<H: Host>(
    host: &H,
    host_id: &str,
) -> BTreeMap<String, AcpDiscoveredCatalog> {
    let map: ModelsCacheMap = store::get(host, NAMESPACE, MODELS_CACHE_KEY)
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
    let prefix = format!("{host_id}:");
    map.into_iter()
        .filter_map(|(k, v)| k.strip_prefix(&prefix).map(|h| (h.to_owned(), v)))
        .collect()
}

pub(crate) async fn load_cached_catalog<H: Host>(
    host: &H,
    host_id: &str,
    harness_id: &str,
) -> Option<AcpDiscoveredCatalog> {
    let map: ModelsCacheMap = store::get(host, NAMESPACE, MODELS_CACHE_KEY)
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
    map.get(&cache_key(host_id, harness_id)).cloned()
}

pub(crate) async fn save_cached_catalog<H: Host>(
    host: &H,
    host_id: &str,
    harness_id: &str,
    catalog: &AcpDiscoveredCatalog,
) -> Result<(), HostError> {
    let mut map: ModelsCacheMap = store::get(host, NAMESPACE, MODELS_CACHE_KEY)
        .await?
        .unwrap_or_default();
    map.insert(cache_key(host_id, harness_id), catalog.clone());
    store::put(host, NAMESPACE, MODELS_CACHE_KEY, &map).await
}

pub(crate) async fn clear_cached_catalog<H: Host>(host: &H, host_id: &str, harness_id: &str) {
    let Ok(Some(mut map)) = store::get::<ModelsCacheMap, _>(host, NAMESPACE, MODELS_CACHE_KEY).await
    else {
        return;
    };
    if map.remove(&cache_key(host_id, harness_id)).is_some() {
        let _ = store::put(host, NAMESPACE, MODELS_CACHE_KEY, &map).await;
    }
}

pub(crate) async fn refresh_models_rpc<H: Host>(
    host: &H,
    req: AcpHarnessAuthReq,
) -> Result<Value, HostError> {
    let cfg = load_config(host).await?;
    let harness = find_harness(host, &cfg, &req.harness_id).await?;
    let endpoint = resolve_active_endpoint(host, &cfg, "models").await?;
    let catalog = fetch_and_cache(host, &endpoint, &harness).await?;
    sync_provider_preset(host, &cfg).await;
    let _ = call_void(
        host,
        services::PROVIDERS,
        "refresh_models",
        &json!({ "provider_id": harness_provider_id(&harness.id) }),
    )
    .await;
    emit_updated(host).await?;
    encode(&catalog)
}

pub(crate) async fn list_models_rpc<H: Host>(
    host: &H,
    input: Value,
) -> Result<Value, HostError> {
    let harness_id = harness_id_from_list_req(&input).ok_or_else(|| {
        HostError::new("invalid_request", "missing harness identifier for list_models")
    })?;
    let cfg = load_config(host).await?;
    let harness = find_harness(host, &cfg, &harness_id).await?;
    let endpoint = resolve_active_endpoint(host, &cfg, "list-models").await?;
    let catalog = fetch_and_cache(host, &endpoint, &harness).await?;
    Ok(catalog_to_list_models_value(&catalog))
}

fn harness_id_from_list_req(input: &Value) -> Option<String> {
    if let Some(proto) = input.get("protocol").and_then(Value::as_str)
        && let Some(id) = proto.strip_prefix("acp:")
        && !id.trim().is_empty()
    {
        return Some(id.trim().to_owned());
    }
    input
        .get("provider_id")
        .and_then(Value::as_str)
        .and_then(|id| id.strip_prefix("acp_"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn catalog_to_list_models_value(catalog: &AcpDiscoveredCatalog) -> Value {
    let mut models = Vec::with_capacity(catalog.models.len());
    let mut labels = BTreeMap::new();
    let mut reasoning = BTreeMap::new();
    let mut vision = BTreeMap::new();
    for m in &catalog.models {
        models.push(m.id.clone());
        labels.insert(m.id.clone(), m.label.clone());
        if !m.reasoning_levels.is_empty() {
            reasoning.insert(m.id.clone(), m.reasoning_levels.clone());
        }
        vision.insert(m.id.clone(), true);
    }
    json!({
        "models": models,
        "model_labels": labels,
        "reasoning_levels": reasoning,
        "vision": vision,
    })
}

pub(crate) async fn fetch_and_cache<H: Host>(
    host: &H,
    endpoint: &AcpHostEndpoint,
    harness: &AcpHarnessProfile,
) -> Result<AcpDiscoveredCatalog, HostError> {
    let mut headers = endpoint.headers.clone();
    headers.insert("content-type".to_owned(), "application/json".to_owned());
    let serialized = serde_json::to_string(&AcpProxyModelsReq {
        harness: harness.clone(),
    })
    .map_err(|err| HostError::new("encode_error", err.to_string()))?;
    let http_req = HttpRequest {
        method: "POST".to_owned(),
        url: append_url_path(&endpoint.endpoint_url, "/v1/models"),
        headers,
        body: Some(serialized),
        timeout_ms: None,
    };
    let resp: HttpResponse = call_json(host, services::HTTP, "request", &http_req).await?;
    if resp.status >= 400 {
        let detail = serde_json::from_str::<Value>(&resp.body)
            .ok()
            .and_then(|v| v.get("error").and_then(Value::as_str).map(str::to_owned))
            .unwrap_or_else(|| format!("HTTP {}", resp.status));
        return Err(HostError::new(
            "acp_models_http",
            format!("Model discovery failed: {detail}"),
        ));
    }
    let catalog: AcpDiscoveredCatalog = serde_json::from_str(&resp.body).map_err(|err| {
        HostError::new(
            "acp_models_decode",
            format!("Invalid models response from ACP proxy: {err}"),
        )
    })?;
    if !catalog.models.is_empty() {
        let _ = save_cached_catalog(host, &endpoint.host_id, &harness.id, &catalog).await;
    }
    Ok(catalog)
}

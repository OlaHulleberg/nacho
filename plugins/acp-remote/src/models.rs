use std::collections::BTreeMap;

use nacho_contracts::acp_remote::{
    AcpDiscoveredCatalog, AcpHarnessAuthReq, AcpHarnessProfile, AcpHostEndpoint,
    AcpProxyModelsReq, AcpRemoteConfig,
};
use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::services;
use serde_json::{Value, json};

use crate::api::{
    append_url_path, emit_updated, find_harness, load_config, sync_provider_preset,
};
use crate::auth::{PROXY_JSON_TIMEOUT_MS, ProxyCall, post_proxy_json_with_retry};
use crate::host::{Host, HostError, call_json, encode};
use crate::manifest::NAMESPACE;
use crate::store;

const LEGACY_MODELS_CACHE_KEY: &str = "discovered_models";
const MODELS_CACHE_PREFIX: &str = "discovered_models:";

type ModelsCacheMap = BTreeMap<String, AcpDiscoveredCatalog>;

fn cache_key(host_id: &str, harness_id: &str) -> String {
    format!("{host_id}:{harness_id}")
}

fn entry_kv_key(host_id: &str, harness_id: &str) -> String {
    format!("{MODELS_CACHE_PREFIX}{host_id}:{harness_id}")
}

pub(crate) async fn load_cached_for_host<H: Host>(
    host: &H,
    host_id: &str,
) -> BTreeMap<String, AcpDiscoveredCatalog> {
    let legacy: ModelsCacheMap = store::get(host, NAMESPACE, LEGACY_MODELS_CACHE_KEY)
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
    let legacy_prefix = format!("{host_id}:");
    let mut out: BTreeMap<String, AcpDiscoveredCatalog> = legacy
        .into_iter()
        .filter_map(|(k, v)| k.strip_prefix(&legacy_prefix).map(|h| (h.to_owned(), v)))
        .collect();
    let kv_prefix = format!("{MODELS_CACHE_PREFIX}{host_id}:");
    if let Ok(entries) = store::list::<AcpDiscoveredCatalog, _>(host, NAMESPACE, &kv_prefix).await {
        for (k, v) in entries {
            if let Some(harness_id) = k.strip_prefix(&kv_prefix) {
                out.insert(harness_id.to_owned(), v);
            }
        }
    }
    out
}

pub(crate) async fn load_cached_catalog<H: Host>(
    host: &H,
    host_id: &str,
    harness_id: &str,
) -> Option<AcpDiscoveredCatalog> {
    if let Ok(Some(cat)) = store::get(host, NAMESPACE, &entry_kv_key(host_id, harness_id)).await {
        return Some(cat);
    }
    let legacy: ModelsCacheMap = store::get(host, NAMESPACE, LEGACY_MODELS_CACHE_KEY)
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
    legacy.get(&cache_key(host_id, harness_id)).cloned()
}

pub(crate) async fn save_cached_catalog<H: Host>(
    host: &H,
    host_id: &str,
    harness_id: &str,
    catalog: &AcpDiscoveredCatalog,
) -> Result<(), HostError> {
    store::put(host, NAMESPACE, &entry_kv_key(host_id, harness_id), catalog).await
}

pub(crate) async fn clear_cached_catalog<H: Host>(host: &H, host_id: &str, harness_id: &str) {
    let _ = store::delete(host, NAMESPACE, &entry_kv_key(host_id, harness_id)).await;
    let Ok(Some(mut map)) =
        store::get::<ModelsCacheMap, _>(host, NAMESPACE, LEGACY_MODELS_CACHE_KEY).await
    else {
        return;
    };
    if map.remove(&cache_key(host_id, harness_id)).is_some() {
        let _ = store::put(host, NAMESPACE, LEGACY_MODELS_CACHE_KEY, &map).await;
    }
}

pub(crate) async fn refresh_models_rpc<H: Host>(
    host: &H,
    req: AcpHarnessAuthReq,
) -> Result<Value, HostError> {
    let cfg = load_config(host).await?;
    let harness = find_harness(host, &cfg, &req.harness_id).await?;
    let catalog = fetch_and_cache_with_retry(host, &cfg, &harness).await?;
    sync_provider_preset(host, &cfg).await;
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
    let catalog = fetch_and_cache_with_retry(host, &cfg, &harness).await?;
    Ok(catalog_to_list_models_value(&catalog))
}

async fn fetch_and_cache_with_retry<H: Host>(
    host: &H,
    cfg: &AcpRemoteConfig,
    harness: &AcpHarnessProfile,
) -> Result<AcpDiscoveredCatalog, HostError> {
    let body = AcpProxyModelsReq {
        harness: harness.clone(),
        force: false,
    };
    let (endpoint, catalog): (AcpHostEndpoint, AcpDiscoveredCatalog) = post_proxy_json_with_retry(
        host,
        cfg,
        ProxyCall::new("/v1/models", &body),
    )
    .await?;
    if !catalog.models.is_empty() {
        let _ = save_cached_catalog(host, &endpoint.host_id, &harness.id, &catalog).await;
    }
    Ok(catalog)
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
        force: false,
    })
    .map_err(|err| HostError::new("encode_error", err.to_string()))?;
    let http_req = HttpRequest {
        method: "POST".to_owned(),
        url: append_url_path(&endpoint.endpoint_url, "/v1/models"),
        headers,
        body: Some(serialized),
        timeout_ms: Some(PROXY_JSON_TIMEOUT_MS),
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

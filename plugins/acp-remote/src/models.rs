use std::collections::BTreeMap;

use nacho_contracts::acp_remote::{
    AcpDiscoveredCatalog, AcpHarnessAuthReq, AcpHarnessProfile, AcpHostEndpoint, AcpProxyModelsReq,
};
use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::services;
use serde_json::Value;

use crate::api::{
    append_url_path, emit_updated, find_harness, load_config, resolve_active_endpoint,
    sync_provider_preset,
};
use crate::host::{Host, HostError, call_json, encode};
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
    emit_updated(host).await?;
    encode(&catalog)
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
    };
    let resp: HttpResponse = call_json(host, services::HTTP, "request", &http_req).await?;
    if resp.status >= 400 {
        return Err(HostError::new(
            "acp_models_http",
            format!("ACP proxy /v1/models returned HTTP {}", resp.status),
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

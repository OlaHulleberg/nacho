use std::collections::BTreeMap;

use nacho_contracts::acp_remote::{
    AcpDiscoveredCatalog, AcpHarnessAuthReq, AcpHarnessProfile, AcpHostEndpoint,
    AcpProxyModelsBatchReq, AcpProxyModelsBatchRes, AcpProxyModelsReq, AcpRemoteConfig,
};
use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::services;
use serde_json::{Value, json};

use crate::api::{
    append_url_path, effective_harnesses, emit_updated, find_harness, harness_provider_id,
    load_config, resolve_active_endpoint, resolve_active_endpoint_opt, sync_provider_preset,
};
use crate::auth::{
    ProxyCall, proxy_timeout, is_retryable_http_status, post_proxy_json_with_retry,
};
use crate::host::{Host, HostError, call_json, encode, join_all};
use crate::manifest::{NAMESPACE, STATIC_HOST_ID};
use crate::store;

const MODELS_CACHE_PREFIX: &str = "discovered_models:";

type BatchCatalogMap = BTreeMap<String, Result<AcpDiscoveredCatalog, String>>;

enum BatchModelsAttempt {
    Ok(AcpProxyModelsBatchRes),
    Retryable(HostError),
    Fatal(HostError),
}

enum BatchInputSlot {
    Valid {
        provider_id: String,
        harness_id: String,
    },
    Invalid {
        provider_id: String,
        error: String,
    },
}

fn entry_kv_key(host_id: &str, harness_id: &str) -> String {
    format!("{MODELS_CACHE_PREFIX}{host_id}:{harness_id}")
}

pub(crate) async fn load_cached_for_host<H: Host>(
    host: &H,
    host_id: &str,
) -> BTreeMap<String, AcpDiscoveredCatalog> {
    let mut out = BTreeMap::new();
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
    store::get(host, NAMESPACE, &entry_kv_key(host_id, harness_id))
        .await
        .ok()
        .flatten()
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
}

pub(crate) async fn refresh_models_rpc<H: Host>(
    host: &H,
    req: AcpHarnessAuthReq,
) -> Result<Value, HostError> {
    let cfg = load_config(host).await?;
    let harness = find_harness(host, &cfg, &req.harness_id).await?;
    let catalog = fetch_and_cache_with_retry(host, &cfg, &harness, true).await?;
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
    let force = input.get("force").and_then(Value::as_bool).unwrap_or(false);
    let cfg = load_config(host).await?;
    let harness = find_harness(host, &cfg, &harness_id).await?;
    let catalog = fetch_and_cache_with_retry(host, &cfg, &harness, force).await?;
    Ok(catalog_to_list_models_value(&catalog))
}

pub(crate) async fn list_models_batch_rpc<H: Host>(
    host: &H,
    input: Value,
) -> Result<Value, HostError> {
    let raw_items = input
        .get("items")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            HostError::new("invalid_request", "missing items array for list_models_batch")
        })?;
    if raw_items.is_empty() {
        return Ok(json!({ "items": [] }));
    }
    let force = input.get("force").and_then(Value::as_bool).unwrap_or(false);
    let cfg = load_config(host).await?;
    let harnesses: BTreeMap<String, AcpHarnessProfile> = effective_harnesses(host, &cfg)
        .await?
        .into_iter()
        .map(|h| (h.id.clone(), h))
        .collect();
    let (slots, targets) = plan_batch_targets(raw_items, &harnesses, force);
    if targets.is_empty() {
        return Ok(json!({ "items": render_batch_items(&slots, &BTreeMap::new()) }));
    }
    let (endpoint, results) = fetch_models_batch_with_retry(host, &cfg, &targets, force).await?;
    save_batch_catalogs(host, &endpoint.host_id, &results).await;
    Ok(json!({ "items": render_batch_items(&slots, &results) }))
}

fn plan_batch_targets(
    raw_items: &[Value],
    harnesses: &BTreeMap<String, AcpHarnessProfile>,
    force: bool,
) -> (Vec<BatchInputSlot>, Vec<(AcpHarnessProfile, bool)>) {
    let mut slots = Vec::with_capacity(raw_items.len());
    let mut targets: Vec<(AcpHarnessProfile, bool)> = Vec::new();
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    for item in raw_items {
        let raw_provider = item
            .get("provider_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        let Some(harness_id) = harness_id_from_list_req(item) else {
            slots.push(BatchInputSlot::Invalid {
                provider_id: raw_provider.to_owned(),
                error: "missing harness identifier for list_models_batch".to_owned(),
            });
            continue;
        };
        let provider_id = if raw_provider.is_empty() {
            harness_provider_id(&harness_id)
        } else {
            raw_provider.to_owned()
        };
        let Some(harness) = harnesses.get(&harness_id) else {
            slots.push(BatchInputSlot::Invalid {
                provider_id,
                error: format!("Unknown ACP harness `{harness_id}`"),
            });
            continue;
        };
        let item_force = force || item.get("force").and_then(Value::as_bool).unwrap_or(false);
        if let Some(&idx) = seen.get(&harness_id) {
            targets[idx].1 |= item_force;
        } else {
            seen.insert(harness_id.clone(), targets.len());
            targets.push((harness.clone(), item_force));
        }
        slots.push(BatchInputSlot::Valid {
            provider_id,
            harness_id,
        });
    }
    (slots, targets)
}

async fn fetch_models_batch_with_retry<H: Host>(
    host: &H,
    cfg: &AcpRemoteConfig,
    targets: &[(AcpHarnessProfile, bool)],
    force: bool,
) -> Result<(AcpHostEndpoint, BatchCatalogMap), HostError> {
    let mut endpoint = resolve_active_endpoint(host, cfg, None).await?;
    let mut attempt = post_models_batch(host, &endpoint, targets, force).await;
    if matches!(attempt, BatchModelsAttempt::Retryable(_)) && cfg.active_host_id != STATIC_HOST_ID {
        endpoint = resolve_active_endpoint_opt(host, cfg, None, true).await?;
        attempt = post_models_batch(host, &endpoint, targets, force).await;
    }
    let results = match attempt {
        BatchModelsAttempt::Ok(batch) => collect_batch_catalogs(batch),
        BatchModelsAttempt::Retryable(err) | BatchModelsAttempt::Fatal(err) => return Err(err),
    };
    Ok((endpoint, results))
}

async fn post_models_batch<H: Host>(
    host: &H,
    endpoint: &AcpHostEndpoint,
    targets: &[(AcpHarnessProfile, bool)],
    force: bool,
) -> BatchModelsAttempt {
    let mut headers = endpoint.headers.clone();
    headers.insert("content-type".to_owned(), "application/json".to_owned());
    let payload = AcpProxyModelsBatchReq {
        harnesses: targets
            .iter()
            .map(|(harness, item_force)| AcpProxyModelsReq {
                harness: harness.clone(),
                force: force || *item_force,
            })
            .collect(),
        force,
    };
    let serialized = match serde_json::to_string(&payload) {
        Ok(text) => text,
        Err(err) => return BatchModelsAttempt::Fatal(HostError::new("encode_error", err.to_string())),
    };
    let http_req = HttpRequest {
        method: "POST".to_owned(),
        url: append_url_path(&endpoint.endpoint_url, "/v1/models/batch"),
        headers,
        body: Some(serialized),
        timeout_ms: targets.iter().map(|(h, _)| proxy_timeout(h)).max(),
    };
    let resp: HttpResponse = match call_json(host, services::HTTP, "request", &http_req).await {
        Ok(resp) => resp,
        Err(err) => return BatchModelsAttempt::Retryable(err),
    };
    if resp.status >= 400 {
        let err = HostError::new(
            "acp_models_http",
            format!("Model discovery failed: {}", extract_http_error(resp.status, &resp.body)),
        );
        return if is_retryable_http_status(resp.status) {
            BatchModelsAttempt::Retryable(err)
        } else {
            BatchModelsAttempt::Fatal(err)
        };
    }
    match serde_json::from_str::<AcpProxyModelsBatchRes>(&resp.body) {
        Ok(parsed) => BatchModelsAttempt::Ok(parsed),
        Err(err) => BatchModelsAttempt::Fatal(HostError::new(
            "acp_models_decode",
            format!("Invalid models batch response from ACP proxy: {err}"),
        )),
    }
}

fn collect_batch_catalogs(batch: AcpProxyModelsBatchRes) -> BatchCatalogMap {
    let mut out = BTreeMap::new();
    for item in batch.items {
        let entry = match (item.error, item.result) {
            (Some(err), _) if !err.trim().is_empty() => Err(err),
            (_, Some(catalog)) => Ok(catalog),
            _ => Err("Model discovery returned no result".to_owned()),
        };
        out.insert(item.harness_id, entry);
    }
    out
}

async fn save_batch_catalogs<H: Host>(host: &H, host_id: &str, results: &BatchCatalogMap) {
    let saves: Vec<_> = results
        .iter()
        .filter_map(|(harness_id, outcome)| {
            outcome
                .as_ref()
                .ok()
                .filter(|catalog| !catalog.models.is_empty())
                .map(|catalog| save_cached_catalog(host, host_id, harness_id, catalog))
        })
        .collect();
    let _ = join_all(saves).await;
}

fn render_batch_items(slots: &[BatchInputSlot], results: &BatchCatalogMap) -> Vec<Value> {
    slots
        .iter()
        .map(|slot| match slot {
            BatchInputSlot::Invalid { provider_id, error } => batch_item_err(provider_id, error),
            BatchInputSlot::Valid {
                provider_id,
                harness_id,
            } => match results.get(harness_id) {
                Some(Ok(catalog)) => batch_item_ok(provider_id, catalog),
                Some(Err(err)) => batch_item_err(provider_id, err),
                None => batch_item_err(provider_id, "Missing model discovery result"),
            },
        })
        .collect()
}

fn batch_item_ok(provider_id: &str, catalog: &AcpDiscoveredCatalog) -> Value {
    let mut val = catalog_to_list_models_value(catalog);
    if let Some(obj) = val.as_object_mut() {
        obj.insert("provider_id".to_owned(), json!(provider_id));
        obj.insert("error".to_owned(), Value::Null);
    }
    val
}

fn batch_item_err(provider_id: &str, error: &str) -> Value {
    json!({
        "provider_id": provider_id,
        "models": [],
        "model_labels": {},
        "reasoning_levels": {},
        "reasoning_options": {},
        "vision": {},
        "error": error,
    })
}

async fn fetch_and_cache_with_retry<H: Host>(
    host: &H,
    cfg: &AcpRemoteConfig,
    harness: &AcpHarnessProfile,
    force: bool,
) -> Result<AcpDiscoveredCatalog, HostError> {
    let body = AcpProxyModelsReq {
        harness: harness.clone(),
        force,
    };
    let (endpoint, catalog): (AcpHostEndpoint, AcpDiscoveredCatalog) = post_proxy_json_with_retry(
        host,
        cfg,
        ProxyCall::new("/v1/models", &body).with_timeout(proxy_timeout(&body.harness)),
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

pub(crate) fn selected_tier(
    catalog: Option<&AcpDiscoveredCatalog>,
    config: &nacho_contracts::llm::ModelConfig,
) -> Option<String> {
    let requested = config.service_tier.as_ref()?;
    let model = catalog?.models.iter().find(|m| m.id == config.model)?;
    model
        .service_tiers
        .iter()
        .find(|t| &t.id == requested)
        .map(|t| t.id.clone())
}

pub(crate) fn service_tiers(
    catalog: &AcpDiscoveredCatalog,
) -> BTreeMap<String, Vec<nacho_contracts::providers::ServiceTier>> {
    catalog
        .models
        .iter()
        .filter(|m| !m.service_tiers.is_empty())
        .map(|m| (m.id.clone(), m.service_tiers.clone()))
        .collect()
}

fn catalog_to_list_models_value(catalog: &AcpDiscoveredCatalog) -> Value {
    let mut models = Vec::with_capacity(catalog.models.len());
    let mut labels = BTreeMap::new();
    let mut reasoning = BTreeMap::new();
    let mut reasoning_options = BTreeMap::new();
    let mut audio = BTreeMap::new();
    let mut vision = BTreeMap::new();
    for m in &catalog.models {
        models.push(m.id.clone());
        labels.insert(m.id.clone(), m.label.clone());
        reasoning.insert(m.id.clone(), m.reasoning_levels.clone());
        reasoning_options.insert(m.id.clone(), m.reasoning_options.clone());
        audio.insert(m.id.clone(), m.supports_audio);
        vision.insert(m.id.clone(), true);
    }
    json!({
        "models": models,
        "model_labels": labels,
        "reasoning_levels": reasoning,
        "reasoning_options": reasoning_options,
        "service_tiers": service_tiers(catalog),
        "audio": audio,
        "vision": vision,
    })
}

pub(crate) async fn fetch_and_cache<H: Host>(
    host: &H,
    endpoint: &AcpHostEndpoint,
    harness: &AcpHarnessProfile,
    force: bool,
) -> Result<AcpDiscoveredCatalog, HostError> {
    let catalog = fetch_models_on_endpoint(host, endpoint, harness, force).await?;
    if !catalog.models.is_empty() {
        let _ = save_cached_catalog(host, &endpoint.host_id, &harness.id, &catalog).await;
    }
    Ok(catalog)
}

async fn fetch_models_on_endpoint<H: Host>(
    host: &H,
    endpoint: &AcpHostEndpoint,
    harness: &AcpHarnessProfile,
    force: bool,
) -> Result<AcpDiscoveredCatalog, HostError> {
    let mut headers = endpoint.headers.clone();
    headers.insert("content-type".to_owned(), "application/json".to_owned());
    let serialized = serde_json::to_string(&AcpProxyModelsReq {
        harness: harness.clone(),
        force,
    })
    .map_err(|err| HostError::new("encode_error", err.to_string()))?;
    let http_req = HttpRequest {
        method: "POST".to_owned(),
        url: append_url_path(&endpoint.endpoint_url, "/v1/models"),
        headers,
        body: Some(serialized),
        timeout_ms: Some(proxy_timeout(harness)),
    };
    let resp: HttpResponse = call_json(host, services::HTTP, "request", &http_req).await?;
    if resp.status >= 400 {
        let detail = extract_http_error(resp.status, &resp.body);
        return Err(HostError::new(
            "acp_models_http",
            format!("Model discovery failed: {detail}"),
        ));
    }
    serde_json::from_str(&resp.body).map_err(|err| {
        HostError::new(
            "acp_models_decode",
            format!("Invalid models response from ACP proxy: {err}"),
        )
    })
}

fn extract_http_error(status: u16, body: &str) -> String {
    serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| v.get("error").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_else(|| format!("HTTP {status}"))
}

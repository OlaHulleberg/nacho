use std::collections::BTreeMap;
use std::sync::Mutex;

use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::model_catalog::{CatalogProviderRef, ModelCapabilities, ModelPricing};
use nacho_contracts::services;
use nacho_contracts::storage::{KvGetReq, KvGetRes, KvPutReq};
use serde::{Deserialize, Serialize};

use crate::host::{Host, call_json, call_void, encode};

const MODELS_DEV_URL: &str = "https://models.dev/api.json";
const NAMESPACE: &str = "catalog_models_dev";
const CATALOG_KEY: &str = "capabilities";
pub(crate) const SCHEMA: u32 = 2;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct StoredCatalog {
    pub schema: u32,
    pub fetched: bool,
    pub providers: BTreeMap<String, BTreeMap<String, ModelCapabilities>>,
}

#[derive(Default)]
pub(crate) struct CatalogCache {
    cached: Mutex<Option<StoredCatalog>>,
}

impl CatalogCache {
    pub(crate) fn get(&self) -> Option<StoredCatalog> {
        self.cached
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    pub(crate) fn set(&self, catalog: StoredCatalog) {
        *self
            .cached
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(catalog);
    }

    pub(crate) fn invalidate(&self) {
        *self
            .cached
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = None;
    }
}

#[derive(Debug, Deserialize)]
struct RawProvider {
    #[serde(default)]
    api: Option<String>,
    #[serde(default)]
    models: BTreeMap<String, RawModel>,
}

#[derive(Debug, Deserialize)]
struct RawModel {
    #[serde(default)]
    attachment: bool,
    #[serde(default)]
    reasoning: Option<bool>,
    #[serde(default)]
    modalities: Option<RawModalities>,
    #[serde(default)]
    limit: Option<RawLimit>,
    #[serde(default)]
    cost: Option<RawCost>,
}

#[derive(Debug, Deserialize)]
struct RawCost {
    #[serde(default)]
    input: Option<f64>,
    #[serde(default)]
    output: Option<f64>,
    #[serde(default)]
    cache_read: Option<f64>,
    #[serde(default)]
    cache_write: Option<f64>,
}

#[derive(Debug, Deserialize)]
struct RawLimit {
    #[serde(default)]
    context: Option<u32>,
}

#[derive(Debug, Deserialize)]
struct RawModalities {
    #[serde(default)]
    input: Vec<String>,
}

pub(crate) async fn load_cached<H: Host>(host: &H) -> StoredCatalog {
    if let Some(cached) = host.cache().get() {
        return cached;
    }
    let loaded = load_from_storage(host).await;
    if loaded.fetched {
        host.cache().set(loaded.clone());
    }
    loaded
}

async fn load_from_storage<H: Host>(host: &H) -> StoredCatalog {
    let request = KvGetReq {
        namespace: NAMESPACE.to_owned(),
        key: CATALOG_KEY.to_owned(),
    };
    call_json::<_, _, KvGetRes>(host, services::STORAGE, "kv_get", &request)
        .await
        .ok()
        .and_then(|res| res.value)
        .and_then(|val| serde_json::from_value::<StoredCatalog>(val).ok())
        .unwrap_or_default()
}

pub(crate) async fn refresh<H: Host>(
    host: &H,
    providers: &[CatalogProviderRef],
    force: bool,
) -> (StoredCatalog, bool) {
    if force {
        host.cache().invalidate();
    }
    let cached = load_cached(host).await;
    if !force
        && cached.schema == SCHEMA
        && cached.fetched
        && all_present(&cached, providers)
    {
        return (cached, false);
    }
    let Some(raw) = fetch_raw(host).await else {
        return (cached, false);
    };
    let catalog = extract(&raw, providers);
    let updated = catalog != cached;
    save_cached(host, &catalog).await;
    host.cache().set(catalog.clone());
    (catalog, updated)
}

pub(crate) fn lookup(
    catalog: &StoredCatalog,
    provider_id: &str,
    model: &str,
) -> Option<ModelCapabilities> {
    if let Some(models) = catalog.providers.get(provider_id) {
        return lookup_in(models, model);
    }
    if let Some((prefix, _)) = model.split_once('/')
        && let Some(models) = catalog.providers.get(prefix)
        && let Some(caps) = lookup_in(models, model)
    {
        return Some(caps);
    }
    catalog
        .providers
        .values()
        .find_map(|models| lookup_in(models, model))
}

fn lookup_in(
    models: &BTreeMap<String, ModelCapabilities>,
    model: &str,
) -> Option<ModelCapabilities> {
    if let Some(caps) = models.get(model) {
        return Some(caps.clone());
    }
    let lower = model.to_ascii_lowercase();
    if let Some((_, caps)) = models
        .iter()
        .find(|(key, _)| key.to_ascii_lowercase() == lower)
    {
        return Some(caps.clone());
    }
    let stripped = lower.rsplit('/').next().unwrap_or(&lower);
    models
        .iter()
        .find(|(key, _)| key.rsplit('/').next().unwrap_or(key).to_ascii_lowercase() == stripped)
        .map(|(_, caps)| caps.clone())
}

fn all_present(catalog: &StoredCatalog, providers: &[CatalogProviderRef]) -> bool {
    providers
        .iter()
        .all(|p| catalog.providers.contains_key(&p.id))
}

async fn save_cached<H: Host>(host: &H, catalog: &StoredCatalog) {
    let Ok(value) = encode(catalog) else {
        return;
    };
    let request = KvPutReq {
        namespace: NAMESPACE.to_owned(),
        key: CATALOG_KEY.to_owned(),
        value,
    };
    let _ = call_void(host, services::STORAGE, "kv_put", &request).await;
}

async fn fetch_raw<H: Host>(host: &H) -> Option<BTreeMap<String, RawProvider>> {
    let mut headers = BTreeMap::new();
    headers.insert("accept".to_owned(), "application/json".to_owned());
    headers.insert("user-agent".to_owned(), "nacho/0.1".to_owned());
    let req = HttpRequest {
        method: "GET".to_owned(),
        url: MODELS_DEV_URL.to_owned(),
        headers,
        body: None,
        timeout_ms: None,
    };
    let resp: HttpResponse = call_json(host, services::HTTP, "request", &req)
        .await
        .ok()?;
    if !(200..300).contains(&resp.status) {
        return None;
    }
    serde_json::from_str(&resp.body).ok()
}

fn extract(
    raw: &BTreeMap<String, RawProvider>,
    requested: &[CatalogProviderRef],
) -> StoredCatalog {
    let mut providers = BTreeMap::new();
    for item in requested {
        let mut models = BTreeMap::new();
        for key in candidate_keys(&item.id) {
            if let Some(entry) = raw.get(key) {
                merge_models(&mut models, entry);
            }
        }
        if models.is_empty()
            && let Some(entry) = match_by_api_url(raw, &item.base_url)
        {
            merge_models(&mut models, entry);
        }
        if !models.is_empty() {
            providers.insert(item.id.clone(), models);
        }
    }
    StoredCatalog {
        schema: SCHEMA,
        fetched: true,
        providers,
    }
}

fn candidate_keys(provider_id: &str) -> Vec<&str> {
    match provider_id {
        "gemini" => vec!["google"],
        "ollama" => vec!["ollama-cloud"],
        "alibaba-token-plan" => vec!["alibaba-token-plan", "alibaba-token-plan-cn"],
        other => vec![other],
    }
}

fn match_by_api_url<'a>(
    raw: &'a BTreeMap<String, RawProvider>,
    base_url: &str,
) -> Option<&'a RawProvider> {
    let normalized = base_url.trim().trim_end_matches('/');
    if normalized.is_empty() {
        return None;
    }
    raw.values().find(|entry| {
        entry
            .api
            .as_deref()
            .map(|api| api.trim().trim_end_matches('/'))
            == Some(normalized)
    })
}

fn merge_models(target: &mut BTreeMap<String, ModelCapabilities>, source: &RawProvider) {
    for (model_id, info) in &source.models {
        target
            .entry(model_id.clone())
            .or_insert_with(|| to_capabilities(info));
    }
}

fn to_capabilities(info: &RawModel) -> ModelCapabilities {
    let vision = if let Some(modalities) = &info.modalities
        && !modalities.input.is_empty()
    {
        modalities
            .input
            .iter()
            .any(|item| item.eq_ignore_ascii_case("image"))
    } else {
        info.attachment
    };
    ModelCapabilities {
        vision: Some(vision),
        supports_audio: info.modalities.as_ref().map(|m| {
            m.input.iter().any(|kind| kind.eq_ignore_ascii_case("audio"))
        }),
        reasoning: info.reasoning,
        context_window: info
            .limit
            .as_ref()
            .and_then(|limit| limit.context)
            .filter(|&window| window > 0),
        pricing: info.cost.as_ref().and_then(parse_pricing),
    }
}

fn parse_pricing(cost: &RawCost) -> Option<ModelPricing> {
    let input = cost.input.filter(|v| v.is_finite() && *v >= 0.0)?;
    let output = cost.output.filter(|v| v.is_finite() && *v >= 0.0)?;
    Some(ModelPricing {
        input_per_m: input,
        output_per_m: output,
        cache_read_per_m: cost.cache_read.filter(|v| v.is_finite() && *v >= 0.0),
        cache_write_per_m: cost.cache_write.filter(|v| v.is_finite() && *v >= 0.0),
    })
}

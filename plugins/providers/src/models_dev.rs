use std::collections::BTreeMap;

use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::providers::ProviderPreset;
use nacho_contracts::services;
use nacho_contracts::storage::{KvGetReq, KvGetRes, KvPutReq};
use serde::{Deserialize, Serialize};

use crate::host::{Host, call_json, call_void, encode};
use crate::presets;
use crate::store::{NAMESPACE, ProviderConfig};

const MODELS_DEV_URL: &str = "https://models.dev/api.json";
const CATALOG_KEY: &str = "models_dev_vision";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct ModelsDevCatalog {
    pub fetched: bool,
    pub providers: BTreeMap<String, BTreeMap<String, bool>>,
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
    modalities: Option<RawModalities>,
}

#[derive(Debug, Deserialize)]
struct RawModalities {
    #[serde(default)]
    input: Vec<String>,
}

pub(crate) async fn load_cached<H: Host>(host: &H) -> ModelsDevCatalog {
    let request = KvGetReq {
        namespace: NAMESPACE.to_owned(),
        key: CATALOG_KEY.to_owned(),
    };
    call_json::<_, _, KvGetRes>(host, services::STORAGE, "kv_get", &request)
        .await
        .ok()
        .and_then(|res| res.value)
        .and_then(|val| serde_json::from_value(val).ok())
        .unwrap_or_default()
}

pub(crate) async fn ensure_catalog<H: Host>(
    host: &H,
    registered: &[ProviderPreset],
    configs: &BTreeMap<String, ProviderConfig>,
    force: bool,
) -> ModelsDevCatalog {
    let cached = load_cached(host).await;
    if !force && cached.fetched {
        return cached;
    }
    let Some(raw) = fetch_raw(host).await else {
        return cached;
    };
    let catalog = extract_catalog(&raw, registered, configs);
    save_cached(host, &catalog).await;
    catalog
}

pub(crate) fn lookup(catalog: &ModelsDevCatalog, provider_id: &str, model: &str) -> Option<bool> {
    let models = catalog.providers.get(provider_id)?;
    if let Some(&supported) = models.get(model) {
        return Some(supported);
    }
    let lower = model.to_ascii_lowercase();
    if let Some((_, &supported)) = models
        .iter()
        .find(|(key, _)| key.to_ascii_lowercase() == lower)
    {
        return Some(supported);
    }
    let stripped = lower.rsplit('/').next().unwrap_or(&lower);
    models
        .iter()
        .find(|(key, _)| key.rsplit('/').next().unwrap_or(key).to_ascii_lowercase() == stripped)
        .map(|(_, &supported)| supported)
}

async fn save_cached<H: Host>(host: &H, catalog: &ModelsDevCatalog) {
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
    };
    let resp: HttpResponse = call_json(host, services::HTTP, "request", &req)
        .await
        .ok()?;
    if !(200..300).contains(&resp.status) {
        return None;
    }
    serde_json::from_str(&resp.body).ok()
}

fn extract_catalog(
    raw: &BTreeMap<String, RawProvider>,
    registered: &[ProviderPreset],
    configs: &BTreeMap<String, ProviderConfig>,
) -> ModelsDevCatalog {
    let mut providers = BTreeMap::new();
    for preset in registered {
        let base_url = configs
            .get(&preset.id)
            .and_then(|cfg| presets::non_empty(cfg.base_url.as_deref()))
            .unwrap_or_else(|| preset.default_base_url.clone());
        let mut vision_map = BTreeMap::new();
        for key in candidate_keys(&preset.id) {
            if let Some(entry) = raw.get(key) {
                merge_provider_models(&mut vision_map, entry);
            }
        }
        if vision_map.is_empty()
            && let Some(entry) = match_by_api_url(raw, &base_url)
        {
            merge_provider_models(&mut vision_map, entry);
        }
        if !vision_map.is_empty() {
            providers.insert(preset.id.clone(), vision_map);
        }
    }
    ModelsDevCatalog {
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

fn merge_provider_models(target: &mut BTreeMap<String, bool>, source: &RawProvider) {
    for (model_id, info) in &source.models {
        target
            .entry(model_id.clone())
            .or_insert_with(|| model_supports_image(info));
    }
}

fn model_supports_image(info: &RawModel) -> bool {
    if let Some(modalities) = &info.modalities
        && !modalities.input.is_empty()
    {
        return modalities
            .input
            .iter()
            .any(|item| item.eq_ignore_ascii_case("image"));
    }
    info.attachment
}

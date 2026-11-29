use std::collections::BTreeMap;

use nacho_contracts::llm::ReasoningEffort;
use nacho_contracts::providers::ProviderPreset;
use nacho_contracts::services;
use nacho_contracts::storage::{KvDeleteReq, KvGetReq, KvGetRes, KvListReq, KvListRes, KvPutReq};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::host::{Host, HostError, call_json, call_void, decode, encode};

pub(crate) const NAMESPACE: &str = "providers";
pub(crate) const REGISTRY: &str = "providers_reg";
const ACTIVE: &str = "active";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct ActiveChoice {
    pub provider_id: String,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<ReasoningEffort>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct ProviderConfig {
    pub api_key: Option<String>,
    pub base_url: Option<String>,
    pub custom_model: Option<String>,
    pub fetched_models: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub fetched_reasoning: BTreeMap<String, Vec<ReasoningEffort>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub fetched_vision: BTreeMap<String, bool>,
    pub models_synced: bool,
    pub connected: bool,
}

pub(crate) async fn load_active<H: Host>(host: &H) -> Result<Option<ActiveChoice>, HostError> {
    match get(host, NAMESPACE, ACTIVE).await? {
        Some(value) => decode(value).map(Some),
        None => Ok(None),
    }
}

pub(crate) async fn load_all<H: Host>(
    host: &H,
) -> Result<(Option<ActiveChoice>, BTreeMap<String, ProviderConfig>), HostError> {
    let request = KvListReq {
        namespace: NAMESPACE.to_owned(),
        prefix: String::new(),
    };
    let response: KvListRes = call_json(host, services::STORAGE, "kv_list", &request).await?;
    let mut active = None;
    let mut configs = BTreeMap::new();
    for entry in response.entries {
        if entry.key == ACTIVE {
            active = serde_json::from_value(entry.value).ok();
        } else if let Some(provider_id) = entry.key.strip_prefix("cfg:")
            && let Ok(cfg) = serde_json::from_value(entry.value)
        {
            configs.insert(provider_id.to_owned(), cfg);
        }
    }
    Ok((active, configs))
}

pub(crate) async fn save_active<H: Host>(
    host: &H,
    choice: &ActiveChoice,
) -> Result<(), HostError> {
    put(host, NAMESPACE, ACTIVE, encode(choice)?).await
}

pub(crate) async fn load_config<H: Host>(
    host: &H,
    provider_id: &str,
) -> Result<Option<ProviderConfig>, HostError> {
    match get(host, NAMESPACE, &config_key(provider_id)).await? {
        Some(value) => decode(value).map(Some),
        None => Ok(None),
    }
}

pub(crate) async fn save_config<H: Host>(
    host: &H,
    provider_id: &str,
    config: &ProviderConfig,
) -> Result<(), HostError> {
    put(
        host,
        NAMESPACE,
        &config_key(provider_id),
        encode(config)?,
    )
    .await
}

pub(crate) async fn list_presets<H: Host>(host: &H) -> Result<Vec<ProviderPreset>, HostError> {
    let request = KvListReq {
        namespace: REGISTRY.to_owned(),
        prefix: String::new(),
    };
    let response: KvListRes = call_json(host, services::STORAGE, "kv_list", &request).await?;
    Ok(response
        .entries
        .into_iter()
        .filter_map(|entry| serde_json::from_value(entry.value).ok())
        .collect())
}

pub(crate) async fn save_preset<H: Host>(
    host: &H,
    preset: &ProviderPreset,
) -> Result<(), HostError> {
    put(host, REGISTRY, &preset.id, encode(preset)?).await
}

pub(crate) async fn delete_preset<H: Host>(host: &H, id: &str) -> Result<(), HostError> {
    let request = KvDeleteReq {
        namespace: REGISTRY.to_owned(),
        key: id.to_owned(),
    };
    call_void(host, services::STORAGE, "kv_delete", &request).await
}

fn config_key(provider_id: &str) -> String {
    format!("cfg:{provider_id}")
}

async fn get<H: Host>(
    host: &H,
    namespace: &str,
    key: &str,
) -> Result<Option<Value>, HostError> {
    let request = KvGetReq {
        namespace: namespace.to_owned(),
        key: key.to_owned(),
    };
    let response: KvGetRes = call_json(host, services::STORAGE, "kv_get", &request).await?;
    Ok(response.value)
}

async fn put<H: Host>(
    host: &H,
    namespace: &str,
    key: &str,
    value: Value,
) -> Result<(), HostError> {
    let request = KvPutReq {
        namespace: namespace.to_owned(),
        key: key.to_owned(),
        value,
    };
    call_void(host, services::STORAGE, "kv_put", &request).await
}
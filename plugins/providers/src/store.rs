use std::collections::BTreeMap;

use nacho_contracts::llm::{PermissionMode, ReasoningEffort, ReasoningOption};
use nacho_contracts::providers::{DEFAULT_ACCOUNT_ID, ProviderPreset, normalize_account_id};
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
    pub account_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<ReasoningEffort>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort_value: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service_tier: Option<String>,
    #[serde(default)]
    pub permission_mode: PermissionMode,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct ProviderConfig {
    pub api_key: Option<String>,
    pub base_url: Option<String>,
    pub custom_model: Option<String>,
    pub fetched_models: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub fetched_labels: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub fetched_reasoning: BTreeMap<String, Vec<ReasoningEffort>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub fetched_reasoning_options: BTreeMap<String, Vec<ReasoningOption>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub fetched_audio: BTreeMap<String, bool>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub fetched_service_tiers: BTreeMap<String, Vec<nacho_contracts::providers::ServiceTier>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub fetched_vision: BTreeMap<String, bool>,
    pub models_synced: bool,
    #[serde(default)]
    pub models_synced_at_ms: u64,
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
) -> Result<
    (
        Option<ActiveChoice>,
        BTreeMap<String, ProviderConfig>,
        BTreeMap<String, BTreeMap<String, ProviderConfig>>,
    ),
    HostError,
> {
    let request = KvListReq {
        namespace: NAMESPACE.to_owned(),
        prefix: String::new(),
    };
    let response: KvListRes = call_json(host, services::STORAGE, "kv_list", &request).await?;
    let mut active = None;
    let mut configs = BTreeMap::new();
    let mut accounts: BTreeMap<String, BTreeMap<String, ProviderConfig>> = BTreeMap::new();
    for entry in response.entries {
        if entry.key == ACTIVE {
            active = serde_json::from_value(entry.value).ok();
        } else if let Some(provider_id) = entry.key.strip_prefix("cfg:") {
            if let Ok(cfg) = serde_json::from_value(entry.value) {
                configs.insert(provider_id.to_owned(), cfg);
            }
        } else if let Some((provider_id, account_id)) = parse_account_key(&entry.key)
            && let Ok(cfg) = serde_json::from_value(entry.value)
        {
            accounts
                .entry(provider_id)
                .or_default()
                .insert(account_id, cfg);
        }
    }
    Ok((active, configs, accounts))
}

fn parse_account_key(key: &str) -> Option<(String, String)> {
    let rest = key.strip_prefix("acct:")?;
    let (provider_id, account_id) = rest.split_once(':')?;
    if provider_id.is_empty() || account_id.is_empty() {
        return None;
    }
    Some((provider_id.to_owned(), account_id.to_owned()))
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
    account_id: Option<&str>,
) -> Result<Option<ProviderConfig>, HostError> {
    match get(host, NAMESPACE, &config_key(provider_id, account_id)).await? {
        Some(value) => decode(value).map(Some),
        None => Ok(None),
    }
}

pub(crate) async fn save_config<H: Host>(
    host: &H,
    provider_id: &str,
    account_id: Option<&str>,
    config: &ProviderConfig,
) -> Result<(), HostError> {
    put(
        host,
        NAMESPACE,
        &config_key(provider_id, account_id),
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

fn config_key(provider_id: &str, account_id: Option<&str>) -> String {
    let normalized = normalize_account_id(account_id);
    if normalized == DEFAULT_ACCOUNT_ID {
        format!("cfg:{provider_id}")
    } else {
        format!("acct:{provider_id}:{normalized}")
    }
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
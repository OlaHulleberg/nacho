use std::collections::BTreeMap;

use nacho_contracts::services;
use nacho_contracts::storage::{KvDeleteReq, KvGetReq, KvGetRes, KvPutReq};
use serde_json::Value;

use crate::crypto;
use crate::host::{Host, HostError, call_json, call_void, decode, encode};
use crate::manifest::{
    OFFICIAL_PUBLIC_KEY, OFFICIAL_REPO_ID, OFFICIAL_REPO_NAME, OFFICIAL_REPO_URL,
};
use crate::model::{InstalledRecord, RepoSettings, RepoSource, SignedRepoIndex};

const NAMESPACE: &str = "plugin_repos";
const SOURCES_KEY: &str = "sources";
const SETTINGS_KEY: &str = "settings";
const INSTALLED_KEY: &str = "installed";

pub(crate) async fn load_sources<H: Host>(host: &H) -> Result<Vec<RepoSource>, HostError> {
    match kv_get(host, SOURCES_KEY).await? {
        Some(value) => decode(value),
        None => {
            let defaults = vec![default_official_source()];
            save_sources(host, &defaults).await?;
            Ok(defaults)
        }
    }
}

pub(crate) async fn save_sources<H: Host>(
    host: &H,
    sources: &[RepoSource],
) -> Result<(), HostError> {
    kv_put(host, SOURCES_KEY, encode(&sources)?).await
}

pub(crate) async fn load_settings<H: Host>(host: &H) -> Result<RepoSettings, HostError> {
    match kv_get(host, SETTINGS_KEY).await? {
        Some(value) => decode(value),
        None => Ok(RepoSettings::default()),
    }
}

pub(crate) async fn save_settings<H: Host>(
    host: &H,
    settings: &RepoSettings,
) -> Result<(), HostError> {
    kv_put(host, SETTINGS_KEY, encode(settings)?).await
}

pub(crate) async fn load_index<H: Host>(
    host: &H,
    repo_id: &str,
) -> Result<Option<SignedRepoIndex>, HostError> {
    match kv_get(host, &index_key(repo_id)).await? {
        Some(value) => decode(value).map(Some),
        None => Ok(None),
    }
}

pub(crate) async fn save_index<H: Host>(
    host: &H,
    repo_id: &str,
    index: &SignedRepoIndex,
) -> Result<(), HostError> {
    kv_put(host, &index_key(repo_id), encode(index)?).await
}

pub(crate) async fn delete_index<H: Host>(host: &H, repo_id: &str) -> Result<(), HostError> {
    let req = KvDeleteReq {
        namespace: NAMESPACE.to_owned(),
        key: index_key(repo_id),
    };
    call_void(host, services::STORAGE, "kv_delete", &req).await
}

pub(crate) async fn load_installed<H: Host>(
    host: &H,
) -> Result<BTreeMap<String, InstalledRecord>, HostError> {
    match kv_get(host, INSTALLED_KEY).await? {
        Some(value) => decode(value),
        None => Ok(BTreeMap::new()),
    }
}

pub(crate) async fn save_installed<H: Host>(
    host: &H,
    installed: &BTreeMap<String, InstalledRecord>,
) -> Result<(), HostError> {
    kv_put(host, INSTALLED_KEY, encode(installed)?).await
}

fn default_official_source() -> RepoSource {
    RepoSource {
        id: OFFICIAL_REPO_ID.to_owned(),
        name: OFFICIAL_REPO_NAME.to_owned(),
        description: "Official signed WASM plugin repository for Nacho.".to_owned(),
        url: OFFICIAL_REPO_URL.to_owned(),
        enabled: true,
        public_key: OFFICIAL_PUBLIC_KEY.to_owned(),
        fingerprint: crypto::fingerprint_from_hex(OFFICIAL_PUBLIC_KEY),
        last_synced_at: None,
        last_error: None,
        plugin_count: 0,
    }
}

fn index_key(repo_id: &str) -> String {
    format!("idx:{repo_id}")
}

async fn kv_get<H: Host>(host: &H, key: &str) -> Result<Option<Value>, HostError> {
    let req = KvGetReq {
        namespace: NAMESPACE.to_owned(),
        key: key.to_owned(),
    };
    let res: KvGetRes = call_json(host, services::STORAGE, "kv_get", &req).await?;
    Ok(res.value)
}

async fn kv_put<H: Host>(host: &H, key: &str, value: Value) -> Result<(), HostError> {
    let req = KvPutReq {
        namespace: NAMESPACE.to_owned(),
        key: key.to_owned(),
        value,
    };
    call_void(host, services::STORAGE, "kv_put", &req).await
}

use nacho_contracts::marketplace::InstalledRecord;
use nacho_contracts::services;
use nacho_contracts::storage::{KvDeleteReq, KvGetReq, KvGetRes, KvListReq, KvListRes, KvPutReq};

use crate::catalog::CatalogRecord;
use crate::host::{Host, HostError, call_json, call_void, decode, encode};
use crate::manifest::{
    CATALOG_NAMESPACE, CONFIG_NAMESPACE, DEFAULT_REGISTRY_URL, INSTALLED_NAMESPACE,
};

pub(crate) async fn list<H: Host>(host: &H) -> Result<Vec<InstalledRecord>, HostError> {
    let request = KvListReq {
        namespace: INSTALLED_NAMESPACE.to_owned(),
        prefix: String::new(),
    };
    let response: KvListRes = call_json(host, services::STORAGE, "kv_list", &request).await?;
    let mut records = Vec::with_capacity(response.entries.len());
    for entry in response.entries {
        records.push(decode::<InstalledRecord>(entry.value)?);
    }
    records.sort_by(|left, right| left.id.cmp(&right.id));
    Ok(records)
}

pub(crate) async fn get<H: Host>(
    host: &H,
    key: &str,
) -> Result<Option<InstalledRecord>, HostError> {
    let request = KvGetReq {
        namespace: INSTALLED_NAMESPACE.to_owned(),
        key: key.to_owned(),
    };
    let response: KvGetRes = call_json(host, services::STORAGE, "kv_get", &request).await?;
    match response.value {
        Some(value) => Ok(Some(decode(value)?)),
        None => Ok(None),
    }
}

pub(crate) async fn put<H: Host>(host: &H, record: &InstalledRecord) -> Result<(), HostError> {
    let request = KvPutReq {
        namespace: INSTALLED_NAMESPACE.to_owned(),
        key: record.id.clone(),
        value: encode(record)?,
    };
    call_void(host, services::STORAGE, "kv_put", &request).await
}

pub(crate) async fn delete<H: Host>(host: &H, key: &str) -> Result<(), HostError> {
    let request = KvDeleteReq {
        namespace: INSTALLED_NAMESPACE.to_owned(),
        key: key.to_owned(),
    };
    call_void(host, services::STORAGE, "kv_delete", &request).await
}

pub(crate) async fn catalog_list<H: Host>(host: &H) -> Result<Vec<CatalogRecord>, HostError> {
    let request = KvListReq {
        namespace: CATALOG_NAMESPACE.to_owned(),
        prefix: String::new(),
    };
    let response: KvListRes = call_json(host, services::STORAGE, "kv_list", &request).await?;
    let mut records = Vec::with_capacity(response.entries.len());
    for entry in response.entries {
        records.push(decode::<CatalogRecord>(entry.value)?);
    }
    records.sort_by(|left, right| left.id.cmp(&right.id));
    Ok(records)
}

pub(crate) async fn catalog_get<H: Host>(
    host: &H,
    key: &str,
) -> Result<Option<CatalogRecord>, HostError> {
    let request = KvGetReq {
        namespace: CATALOG_NAMESPACE.to_owned(),
        key: key.to_owned(),
    };
    let response: KvGetRes = call_json(host, services::STORAGE, "kv_get", &request).await?;
    match response.value {
        Some(value) => Ok(Some(decode(value)?)),
        None => Ok(None),
    }
}

pub(crate) async fn catalog_put<H: Host>(
    host: &H,
    record: &CatalogRecord,
) -> Result<(), HostError> {
    let request = KvPutReq {
        namespace: CATALOG_NAMESPACE.to_owned(),
        key: record.id.clone(),
        value: encode(record)?,
    };
    call_void(host, services::STORAGE, "kv_put", &request).await
}

pub(crate) async fn catalog_delete<H: Host>(host: &H, key: &str) -> Result<(), HostError> {
    let request = KvDeleteReq {
        namespace: CATALOG_NAMESPACE.to_owned(),
        key: key.to_owned(),
    };
    call_void(host, services::STORAGE, "kv_delete", &request).await
}

pub(crate) async fn registry_url<H: Host>(host: &H) -> Result<String, HostError> {
    let request = KvGetReq {
        namespace: CONFIG_NAMESPACE.to_owned(),
        key: "registry_url".to_owned(),
    };
    let response: KvGetRes = call_json(host, services::STORAGE, "kv_get", &request).await?;
    let stored = response
        .value
        .and_then(|value| value.as_str().map(str::to_owned))
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    Ok(stored.unwrap_or_else(|| DEFAULT_REGISTRY_URL.to_owned()))
}

pub(crate) async fn set_registry_url<H: Host>(host: &H, url: &str) -> Result<String, HostError> {
    let trimmed = url.trim();
    let effective = if trimmed.is_empty() {
        DEFAULT_REGISTRY_URL
    } else {
        trimmed
    };
    let request = KvPutReq {
        namespace: CONFIG_NAMESPACE.to_owned(),
        key: "registry_url".to_owned(),
        value: serde_json::Value::String(effective.to_owned()),
    };
    call_void(host, services::STORAGE, "kv_put", &request).await?;
    Ok(effective.to_owned())
}

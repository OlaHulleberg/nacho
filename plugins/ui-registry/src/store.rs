use nacho_contracts::services;
use nacho_contracts::storage::{KvDeleteReq, KvEntry, KvGetReq, KvGetRes, KvListReq, KvListRes, KvPutReq};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::host::{Host, HostError, call_json, call_void, encode};

pub(crate) const SURFACES: &str = "ui_surfaces";
pub(crate) const PROVIDERS: &str = "ui_providers";
pub(crate) const THEMES: &str = "ui_themes";
pub(crate) const LAYOUTS: &str = "ui_layouts";
pub(crate) const KEYBINDINGS: &str = "ui_keybindings";

pub(crate) async fn list<H, T>(host: &H, namespace: &str) -> Result<Vec<T>, HostError>
where
    H: Host,
    T: DeserializeOwned,
{
    let request = KvListReq {
        namespace: namespace.to_owned(),
        prefix: String::new(),
    };
    let response: KvListRes = call_json(host, services::STORAGE, "kv_list", &request).await?;
    Ok(response
        .entries
        .into_iter()
        .filter_map(|entry| decode_entry(entry).ok())
        .collect())
}

fn decode_entry<T: DeserializeOwned>(entry: KvEntry) -> Result<T, HostError> {
    serde_json::from_value(entry.value).map_err(|error| HostError::new("decode", error.to_string()))
}

pub(crate) async fn get<H>(
    host: &H,
    namespace: &str,
    key: &str,
) -> Result<Option<Value>, HostError>
where
    H: Host,
{
    let request = KvGetReq {
        namespace: namespace.to_owned(),
        key: key.to_owned(),
    };
    let response: KvGetRes = call_json(host, services::STORAGE, "kv_get", &request).await?;
    Ok(response.value)
}

pub(crate) async fn put_if_changed<H, T>(
    host: &H,
    namespace: &str,
    key: &str,
    value: &T,
) -> Result<bool, HostError>
where
    H: Host,
    T: Serialize,
{
    let encoded = encode(value)?;
    if get(host, namespace, key).await?.as_ref() == Some(&encoded) {
        return Ok(false);
    }
    let request = KvPutReq {
        namespace: namespace.to_owned(),
        key: key.to_owned(),
        value: encoded,
    };
    call_void(host, services::STORAGE, "kv_put", &request).await?;
    Ok(true)
}

pub(crate) async fn delete<H>(host: &H, namespace: &str, key: &str) -> Result<(), HostError>
where
    H: Host,
{
    let request = KvDeleteReq {
        namespace: namespace.to_owned(),
        key: key.to_owned(),
    };
    call_void(host, services::STORAGE, "kv_delete", &request).await
}

pub(crate) async fn delete_if_present<H>(
    host: &H,
    namespace: &str,
    key: &str,
) -> Result<bool, HostError>
where
    H: Host,
{
    if get(host, namespace, key).await?.is_none() {
        return Ok(false);
    }
    delete(host, namespace, key).await?;
    Ok(true)
}

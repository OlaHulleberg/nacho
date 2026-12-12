use nacho_contracts::services;
use nacho_contracts::storage::{KvDeleteReq, KvEntry, KvListReq, KvListRes, KvPutReq};
use serde::Serialize;
use serde::de::DeserializeOwned;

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

pub(crate) async fn put<H, T>(
    host: &H,
    namespace: &str,
    key: &str,
    value: &T,
) -> Result<(), HostError>
where
    H: Host,
    T: Serialize,
{
    let request = KvPutReq {
        namespace: namespace.to_owned(),
        key: key.to_owned(),
        value: encode(value)?,
    };
    call_void(host, services::STORAGE, "kv_put", &request).await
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

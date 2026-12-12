use nacho_contracts::services;
use nacho_contracts::storage::{KvDeleteReq, KvGetReq, KvGetRes, KvListReq, KvListRes, KvPutReq};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::host::{Host, HostError, call_json, call_void, encode};

pub(crate) async fn get<T, H>(host: &H, namespace: &str, key: &str) -> Result<Option<T>, HostError>
where
    T: DeserializeOwned,
    H: Host,
{
    let req = KvGetReq {
        namespace: namespace.to_owned(),
        key: key.to_owned(),
    };
    let res: KvGetRes = call_json(host, services::STORAGE, "kv_get", &req).await?;
    let Some(value) = res.value else {
        return Ok(None);
    };
    serde_json::from_value(value)
        .map(Some)
        .map_err(|error| HostError::new("storage_decode", error.to_string()))
}

pub(crate) async fn put<T, H>(
    host: &H,
    namespace: &str,
    key: &str,
    value: &T,
) -> Result<(), HostError>
where
    T: Serialize,
    H: Host,
{
    let req = KvPutReq {
        namespace: namespace.to_owned(),
        key: key.to_owned(),
        value: encode(value)?,
    };
    call_void(host, services::STORAGE, "kv_put", &req).await
}

pub(crate) async fn delete<H: Host>(
    host: &H,
    namespace: &str,
    key: &str,
) -> Result<(), HostError> {
    let req = KvDeleteReq {
        namespace: namespace.to_owned(),
        key: key.to_owned(),
    };
    call_void(host, services::STORAGE, "kv_delete", &req).await
}

pub(crate) async fn list<T, H>(
    host: &H,
    namespace: &str,
    prefix: &str,
) -> Result<Vec<(String, T)>, HostError>
where
    T: DeserializeOwned,
    H: Host,
{
    let req = KvListReq {
        namespace: namespace.to_owned(),
        prefix: prefix.to_owned(),
    };
    let res: KvListRes = call_json(host, services::STORAGE, "kv_list", &req).await?;
    Ok(res
        .entries
        .into_iter()
        .filter_map(|entry| serde_json::from_value(entry.value).ok().map(|v| (entry.key, v)))
        .collect())
}

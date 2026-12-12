use nacho_contracts::services;
use nacho_contracts::storage::{KvComparePutReq, KvDeleteReq, KvGetReq, KvGetRes, KvPutReq};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::host::{Host, HostError, call_json, call_void, encode};

pub async fn get<T, H>(host: &H, namespace: &str, key: &str) -> Result<Option<T>, HostError>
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

pub async fn put<T, H>(host: &H, namespace: &str, key: &str, value: &T) -> Result<(), HostError>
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

pub async fn delete<H: Host>(host: &H, namespace: &str, key: &str) -> Result<(), HostError> {
    let req = KvDeleteReq {
        namespace: namespace.to_owned(),
        key: key.to_owned(),
    };
    call_void(host, services::STORAGE, "kv_delete", &req).await
}

pub async fn compare_put<H: Host, T: Serialize>(
    host: &H,
    namespace: &str,
    key: &str,
    expected: Option<Value>,
    value: &T,
) -> Result<bool, HostError> {
    let write = KvPutReq {
        namespace: namespace.to_owned(),
        key: key.to_owned(),
        value: encode(value)?,
    };
    call_json(
        host,
        services::STORAGE,
        "kv_compare_put",
        &KvComparePutReq { write, expected },
    )
    .await
}

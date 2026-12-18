use nacho_contracts::services;
use nacho_contracts::storage::{
    KvComparePutReq, KvGetReq, KvGetRes, KvListReq, KvListRes, KvPutReq,
};
use serde::de::DeserializeOwned;

use crate::host::{Host, HostError, call_json};

const NAMESPACE: &str = "decisions";
const REQUEST_PREFIX: &str = "request:";

pub(crate) async fn get_value<H: Host>(
    host: &H,
    key: &str,
) -> Result<Option<serde_json::Value>, HostError> {
    let req = KvGetReq {
        namespace: NAMESPACE.to_owned(),
        key: key.to_owned(),
    };
    let res: KvGetRes = call_json(host, services::STORAGE, "kv_get", &req).await?;
    Ok(res.value)
}



pub(crate) async fn compare_put<H: Host>(
    host: &H,
    key: &str,
    expected: Option<serde_json::Value>,
    value: serde_json::Value,
) -> Result<bool, HostError> {
    let req = KvComparePutReq {
        write: KvPutReq {
            namespace: NAMESPACE.to_owned(),
            key: key.to_owned(),
            value,
        },
        expected,
    };
    call_json(host, services::STORAGE, "kv_compare_put", &req).await
}

pub(crate) async fn list_prefix<T: DeserializeOwned, H: Host>(
    host: &H,
    prefix: &str,
) -> Result<Vec<(String, T)>, HostError> {
    let req = KvListReq {
        namespace: NAMESPACE.to_owned(),
        prefix: prefix.to_owned(),
    };
    let res: KvListRes = call_json(host, services::STORAGE, "kv_list", &req).await?;
    let mut out = Vec::with_capacity(res.entries.len());
    for entry in res.entries {
        if let Ok(value) = serde_json::from_value::<T>(entry.value) {
            out.push((entry.key, value));
        }
    }
    Ok(out)
}

pub(crate) fn record_key(id: &str) -> String {
    format!("{REQUEST_PREFIX}{id}")
}

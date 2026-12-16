use nacho_contracts::github::GithubConfig;
use nacho_contracts::services;
use nacho_contracts::storage::{
    KvComparePutReq, KvDeleteReq, KvGetReq, KvGetRes, KvListReq, KvListRes, KvPutReq,
};
use serde::de::DeserializeOwned;

use crate::host::{Host, HostError, call_json, call_void, decode, encode};

const NAMESPACE: &str = "github";
const CONFIG_KEY: &str = "config";
pub(crate) const WRITE_POLICY_KEY: &str = "write_policy";
pub(crate) const GRANT_KEY: &str = "write_grant";
pub(crate) const CREDENTIAL_ISSUE_KEY: &str = "credential_issue";
pub(crate) const REQUEST_PREFIX: &str = "write_request:";

pub(crate) async fn load_config<H: Host>(host: &H) -> Result<Option<GithubConfig>, HostError> {
    let req = KvGetReq {
        namespace: NAMESPACE.to_owned(),
        key: CONFIG_KEY.to_owned(),
    };
    let res: KvGetRes = call_json(host, services::STORAGE, "kv_get", &req).await?;
    match res.value {
        Some(value) => Ok(Some(decode(value)?)),
        None => Ok(None),
    }
}

pub(crate) async fn save_config<H: Host>(host: &H, config: &GithubConfig) -> Result<(), HostError> {
    let req = KvPutReq {
        namespace: NAMESPACE.to_owned(),
        key: CONFIG_KEY.to_owned(),
        value: encode(config)?,
    };
    call_void(host, services::STORAGE, "kv_put", &req).await
}

pub(crate) async fn clear_config<H: Host>(host: &H) -> Result<(), HostError> {
    let req = KvDeleteReq {
        namespace: NAMESPACE.to_owned(),
        key: CONFIG_KEY.to_owned(),
    };
    call_void(host, services::STORAGE, "kv_delete", &req).await
}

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

pub(crate) async fn put_value<H: Host>(
    host: &H,
    key: &str,
    value: serde_json::Value,
) -> Result<(), HostError> {
    let req = KvPutReq {
        namespace: NAMESPACE.to_owned(),
        key: key.to_owned(),
        value,
    };
    call_void(host, services::STORAGE, "kv_put", &req).await
}

pub(crate) async fn delete_key<H: Host>(host: &H, key: &str) -> Result<(), HostError> {
    let req = KvDeleteReq {
        namespace: NAMESPACE.to_owned(),
        key: key.to_owned(),
    };
    call_void(host, services::STORAGE, "kv_delete", &req).await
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

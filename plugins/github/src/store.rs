use nacho_contracts::github::GithubConfig;
use nacho_contracts::services;
use nacho_contracts::storage::{KvDeleteReq, KvGetReq, KvGetRes, KvPutReq};

use crate::host::{Host, HostError, call_json, call_void, decode, encode};

const NAMESPACE: &str = "github";
const CONFIG_KEY: &str = "config";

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

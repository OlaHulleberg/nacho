use nacho_contracts::services;
use nacho_contracts::storage::{KvDeleteReq, KvGetReq, KvGetRes, KvPutReq};
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_json, call_void};

const NAMESPACE: &str = "plugin_repos";
const SUMMARY_KEY: &str = "summary";

pub(super) async fn load<H: Host>(host: &H) -> Result<Value, HostError> {
    if let Some(count) = read_cached(host).await {
        return Ok(json!({ "updates_available": count }));
    }
    let state = super::build_state(host).await?;
    Ok(json!({ "updates_available": state.updates_available as u64 }))
}

pub(super) async fn save<H: Host>(host: &H, updates_available: usize) {
    let req = KvPutReq {
        namespace: NAMESPACE.to_owned(),
        key: SUMMARY_KEY.to_owned(),
        value: json!({ "updates_available": updates_available as u64 }),
    };
    let _ = call_void(host, services::STORAGE, "kv_put", &req).await;
}

pub(super) async fn invalidate<H: Host>(host: &H) {
    let req = KvDeleteReq {
        namespace: NAMESPACE.to_owned(),
        key: SUMMARY_KEY.to_owned(),
    };
    let _ = call_void(host, services::STORAGE, "kv_delete", &req).await;
}

async fn read_cached<H: Host>(host: &H) -> Option<u64> {
    let req = KvGetReq {
        namespace: NAMESPACE.to_owned(),
        key: SUMMARY_KEY.to_owned(),
    };
    let res: KvGetRes = call_json(host, services::STORAGE, "kv_get", &req)
        .await
        .ok()?;
    res.value?["updates_available"].as_u64()
}

use crate::host::{Host, HostError, call_json, call_void, decode};
use nacho_contracts::{
    permissions::*,
    services,
    storage::{KvGetRes, KvListRes},
};
use serde_json::{Value, json};

pub async fn put(
    host: &impl Host,
    namespace: &str,
    key: &str,
    value: Value,
) -> Result<(), HostError> {
    call_void(
        host,
        services::STORAGE,
        "kv_put",
        &json!({ "namespace":namespace,"key":key,"value":value }),
    )
    .await
}

pub async fn delete(host: &impl Host, namespace: &str, key: &str) -> Result<(), HostError> {
    call_void(
        host,
        services::STORAGE,
        "kv_delete",
        &json!({ "namespace":namespace,"key":key }),
    )
    .await
}

pub async fn specs(host: &impl Host) -> Result<Vec<PermissionSpec>, HostError> {
    let res: KvListRes = call_json(
        host,
        services::STORAGE,
        "kv_list",
        &json!({"namespace":SPECS_NAMESPACE,"prefix":""}),
    )
    .await?;
    res.entries.into_iter().map(|e| decode(e.value)).collect()
}

pub async fn read(host: &impl Host, id: &str) -> Result<Option<ZoneGrants>, HostError> {
    let res: KvGetRes = call_json(
        host,
        services::STORAGE,
        "kv_get",
        &json!({"namespace":ZONES_NAMESPACE,"key":id}),
    )
    .await?;
    res.value.map(decode).transpose()
}

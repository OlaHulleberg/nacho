use crate::host::{Host, HostError, call_json, decode, encode};
use nacho_contracts::{
    services,
    storage::{KvComparePutReq, KvGetReq, KvGetRes, KvPutReq},
};
use serde::{Serialize, de::DeserializeOwned};

const NS: &str = "boat_lifecycle";

pub(crate) async fn read<H: Host, T: DeserializeOwned>(
    host: &H,
    key: &str,
) -> Result<Option<T>, HostError> {
    let res: KvGetRes = call_json(
        host,
        services::STORAGE,
        "kv_get",
        &KvGetReq {
            namespace: NS.into(),
            key: key.into(),
        },
    )
    .await?;
    res.value.map(decode).transpose()
}

pub(crate) async fn swap<H: Host, T: Serialize>(
    host: &H,
    key: &str,
    old: Option<&T>,
    new: &T,
) -> Result<bool, HostError> {
    let write = KvPutReq {
        namespace: NS.into(),
        key: key.into(),
        value: encode(new)?,
    };
    let req = KvComparePutReq {
        write,
        expected: old.map(encode).transpose()?,
    };
    call_json(host, services::STORAGE, "kv_compare_put", &req).await
}

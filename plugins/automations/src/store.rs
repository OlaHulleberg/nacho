use nacho_contracts::services;
use nacho_contracts::storage::{
    KvComparePutReq, KvDeleteReq, KvGetReq, KvGetRes, KvListReq, KvListRes, KvPutReq,
};
use serde_json::json;

use crate::host::{Host, HostError, call_json, call_void, decode, encode};
use crate::model::Automation;

const NAMESPACE: &str = "automations";
const META: &str = "automations_meta";
const MAX_SEQ_RETRIES: usize = 32;

pub(crate) async fn next_id<H: Host>(host: &H, prefix: &str) -> Result<String, HostError> {
    for _ in 0..MAX_SEQ_RETRIES {
        let current: KvGetRes = call_json(
            host,
            services::STORAGE,
            "kv_get",
            &KvGetReq {
                namespace: META.to_owned(),
                key: "seq".to_owned(),
            },
        )
        .await?;
        let seq = current
            .value
            .as_ref()
            .and_then(|value| value.as_u64())
            .unwrap_or(0)
            .saturating_add(1);
        let compare = KvComparePutReq {
            write: KvPutReq {
                namespace: META.to_owned(),
                key: "seq".to_owned(),
                value: json!(seq),
            },
            expected: current.value,
        };
        if call_json::<_, _, bool>(host, services::STORAGE, "kv_compare_put", &compare).await? {
            return Ok(format!("{prefix}-{seq}"));
        }
    }
    Err(HostError::new(
        "conflict",
        "automation sequence is busy; retry",
    ))
}

pub(crate) async fn save<H: Host>(host: &H, automation: &Automation) -> Result<(), HostError> {
    let put = KvPutReq {
        namespace: NAMESPACE.to_owned(),
        key: automation.id.clone(),
        value: encode(automation)?,
    };
    call_void(host, services::STORAGE, "kv_put", &put).await
}

pub(crate) async fn save_if_match<H: Host>(
    host: &H,
    expected: &Automation,
    automation: &Automation,
) -> Result<bool, HostError> {
    compare_save(host, Some(expected), automation).await
}

pub(crate) async fn compare_save<H: Host>(
    host: &H,
    expected: Option<&Automation>,
    automation: &Automation,
) -> Result<bool, HostError> {
    let compare = KvComparePutReq {
        write: KvPutReq {
            namespace: NAMESPACE.to_owned(),
            key: automation.id.clone(),
            value: encode(automation)?,
        },
        expected: expected.map(encode).transpose()?,
    };
    call_json(host, services::STORAGE, "kv_compare_put", &compare).await
}

pub(crate) async fn load<H: Host>(host: &H, id: &str) -> Result<Option<Automation>, HostError> {
    let response: KvGetRes = call_json(
        host,
        services::STORAGE,
        "kv_get",
        &KvGetReq {
            namespace: NAMESPACE.to_owned(),
            key: id.to_owned(),
        },
    )
    .await?;
    match response.value {
        Some(value) => Ok(Some(decode(value)?)),
        None => Ok(None),
    }
}

pub(crate) async fn list<H: Host>(host: &H) -> Result<Vec<Automation>, HostError> {
    let response: KvListRes = call_json(
        host,
        services::STORAGE,
        "kv_list",
        &KvListReq {
            namespace: NAMESPACE.to_owned(),
            prefix: String::new(),
        },
    )
    .await?;
    let mut items: Vec<Automation> = response
        .entries
        .into_iter()
        .filter_map(|entry| serde_json::from_value::<Automation>(entry.value).ok())
        .collect();
    items.sort_by(|left, right| {
        left.created_at_ms
            .cmp(&right.created_at_ms)
            .then_with(|| left.id.cmp(&right.id))
    });
    Ok(items)
}

pub(crate) async fn remove<H: Host>(host: &H, id: &str) -> Result<(), HostError> {
    let delete = KvDeleteReq {
        namespace: NAMESPACE.to_owned(),
        key: id.to_owned(),
    };
    call_void(host, services::STORAGE, "kv_delete", &delete).await
}

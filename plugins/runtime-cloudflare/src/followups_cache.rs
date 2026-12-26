use nacho_contracts::agent::{FollowUpApplyRes, FollowUpListReq, FollowUpListRes};
use nacho_contracts::services;
use nacho_contracts::storage::{KvComparePutReq, KvGetReq, KvGetRes, KvPutReq};
use nacho_contracts::topics;
use serde_json::{Value, json};

use crate::api::{self, CloudflareConfig};
use crate::host::{Host, HostError, call_json, decode, encode};
use crate::manifest::{NAMESPACE, RUNTIME_ID};
use crate::store;

const PREFIX: &str = "followups:";

fn key(session_id: &str) -> String {
    format!("{PREFIX}{session_id}")
}

fn empty(session_id: &str) -> FollowUpListRes {
    FollowUpListRes {
        session_id: session_id.to_owned(),
        rev: 0,
        items: Vec::new(),
        paused: false,
    }
}

fn decode_list(session_id: &str, value: Option<&Value>) -> FollowUpListRes {
    value
        .and_then(|raw| serde_json::from_value::<FollowUpListRes>(raw.clone()).ok())
        .filter(|list| list.session_id == session_id)
        .unwrap_or_else(|| empty(session_id))
}

async fn read_raw<H: Host>(host: &H, session_id: &str) -> Result<Option<Value>, HostError> {
    let request = KvGetReq {
        namespace: NAMESPACE.to_owned(),
        key: key(session_id),
    };
    let response: KvGetRes = call_json(host, services::STORAGE, "kv_get", &request).await?;
    Ok(response.value)
}

pub(crate) async fn read<H: Host>(host: &H, session_id: &str) -> FollowUpListRes {
    let raw = read_raw(host, session_id).await.ok().flatten();
    decode_list(session_id, raw.as_ref())
}

async fn compare_save<H: Host>(
    host: &H,
    expected: Option<Value>,
    list: &FollowUpListRes,
) -> bool {
    let Ok(value) = encode(list) else {
        return false;
    };
    let request = KvComparePutReq {
        expected,
        write: KvPutReq {
            namespace: NAMESPACE.to_owned(),
            key: key(&list.session_id),
            value,
        },
    };
    call_json(host, services::STORAGE, "kv_compare_put", &request)
        .await
        .unwrap_or(false)
}

pub(crate) async fn store_apply<H: Host>(host: &H, result: &FollowUpApplyRes) {
    let list = FollowUpListRes {
        session_id: result.session_id.clone(),
        rev: result.rev,
        items: result.items.clone(),
        paused: result.paused,
    };
    if merge(host, &list).await {
        notify(host, &list.session_id).await;
    }
}

async fn merge(host: &impl Host, list: &FollowUpListRes) -> bool {
    loop {
        let Ok(expected) = read_raw(host, &list.session_id).await else {
            return false;
        };
        let previous = decode_list(&list.session_id, expected.as_ref());
        if previous.rev > list.rev
            || (previous.rev == list.rev && (list.rev != 0 || same(&previous, list)))
        {
            return false;
        }
        if compare_save(host, expected.clone(), list).await {
            return true;
        }
        if read_raw(host, &list.session_id).await.ok().flatten() == expected {
            return false;
        }
    }
}

pub(crate) async fn push(host: &impl Host, data: Value) {
    if let Ok(list) = decode::<FollowUpListRes>(data)
        && merge(host, &list).await
    {
        notify(host, &list.session_id).await;
    }
}

async fn notify(host: &impl Host, sid: &str) {
    let _ = host
        .emit(
            topics::UI_UPDATED,
            json!({"kind":"sync_pull","id":RUNTIME_ID,"session_id":sid,"action":"followups"}),
        )
        .await;
}

pub(crate) async fn selected(host: &impl Host, reconnect: bool) {
    let id = selected_session(host).await.unwrap_or_default();
    let last = store::get::<String, _>(host, NAMESPACE, "queue_selection")
        .await
        .ok()
        .flatten();
    if !reconnect && last.as_deref() == Some(&id) {
        return;
    }
    let _ = store::put_ephemeral(host, NAMESPACE, "queue_selection", &id).await;
    if !id.is_empty() {
        refresh_one(host, &id).await;
    }
}

async fn selected_session<H: Host>(host: &H) -> Option<String> {
    let studio: Value = store::get(host, "ui_state", "studio")
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
    let id = studio["selected_session_id"]
        .as_str()
        .filter(|_| studio["active_view"] == "chat")?
        .to_owned();
    let runtime: Option<String> = store::get(host, "runtime_threads", &id).await.ok().flatten();
    (runtime.as_deref() == Some(RUNTIME_ID)).then_some(id)
}

async fn fetch<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    session_id: &str,
) -> Result<FollowUpListRes, HostError> {
    let request = encode(&FollowUpListReq {
        session_id: session_id.to_owned(),
    })?;
    let action = format!("service/{}/followups_read", services::LOOP);
    let url = api::logical_endpoint(host, config, session_id, &action).await?;
    let value = api::post_json(host, config, &url, &request).await?;
    decode(value)
}

async fn refresh(host: &impl Host, config: &CloudflareConfig, session_id: &str) -> bool {
    let Ok(expected) = read_raw(host, session_id).await else {
        return false;
    };
    let previous = decode_list(session_id, expected.as_ref());
    let Ok(list) = fetch(host, config, session_id).await else {
        return false;
    };
    if list.session_id != session_id
        || list.rev < previous.rev
        || (list.rev == previous.rev && same(&previous, &list))
    {
        return false;
    }
    if list.rev > 0 {
        return merge(host, &list).await;
    }
    compare_save(host, expected, &list).await
}

fn same(a: &FollowUpListRes, b: &FollowUpListRes) -> bool {
    a.paused == b.paused && a.items == b.items
}

pub(crate) async fn refresh_if_nonempty(host: &impl Host, session_id: &str) {
    if !read(host, session_id).await.items.is_empty() {
        refresh_one(host, session_id).await;
    }
}

pub(crate) async fn refresh_one(host: &impl Host, session_id: &str) {
    if let Ok(config) = api::load_config(host).await
        && refresh(host, &config, session_id).await
    {
        notify(host, session_id).await;
    }
}

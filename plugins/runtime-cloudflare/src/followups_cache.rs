use nacho_contracts::agent::{FollowUpApplyRes, FollowUpListReq, FollowUpListRes};
use nacho_contracts::services;
use nacho_contracts::storage::KvListRes;
use nacho_contracts::topics;
use serde_json::{Value, json};

use crate::api::{self, CloudflareConfig};
use crate::host::{Host, HostError, call_json, decode, encode};
use crate::manifest::{NAMESPACE, RUNTIME_ID};
use crate::store;

const PREFIX: &str = "followups:";
pub(crate) const REFRESH: &str = "runtime_cloudflare.followups_refresh";

fn key(session_id: &str) -> String {
    format!("{PREFIX}{session_id}")
}

fn empty(session_id: &str) -> FollowUpListRes {
    FollowUpListRes {
        session_id: session_id.to_owned(),
        items: Vec::new(),
        paused: false,
    }
}

pub(crate) async fn read<H: Host>(host: &H, session_id: &str) -> FollowUpListRes {
    store::get::<FollowUpListRes, _>(host, NAMESPACE, &key(session_id))
        .await
        .ok()
        .flatten()
        .filter(|list| list.session_id == session_id)
        .unwrap_or_else(|| empty(session_id))
}

async fn save<H: Host>(host: &H, list: &FollowUpListRes) {
    if list.items.is_empty() && !list.paused {
        store::delete(host, NAMESPACE, &key(&list.session_id)).await;
        return;
    }
    let _ = store::put(host, NAMESPACE, &key(&list.session_id), list).await;
}

pub(crate) async fn store_apply<H: Host>(host: &H, result: &FollowUpApplyRes) {
    let list = FollowUpListRes {
        session_id: result.session_id.clone(),
        items: result.items.clone(),
        paused: result.paused,
    };
    save(host, &list).await;
}

pub(crate) async fn schedule_refresh(host: &impl Host, session_id: &str) {
    if read(host, session_id).await.items.is_empty() {
        return;
    }
    schedule(host, session_id, 250).await;
}

async fn schedule(host: &impl Host, session_id: &str, delay: u64) {
    let timer = json!({
        "timer_id": format!("{REFRESH}:{session_id}"),
        "owner_plugin_id": crate::manifest::ID,
        "topic": REFRESH,
        "delay_ms": delay,
        "payload": { "session_id": session_id }
    });
    let _ = host.call(services::TIMER, "schedule", timer).await;
}

async fn cached_sessions<H: Host>(host: &H) -> Result<Vec<String>, HostError> {
    let response: KvListRes = call_json(
        host,
        services::STORAGE,
        "kv_list",
        &json!({ "namespace": NAMESPACE, "prefix": PREFIX }),
    )
    .await?;
    Ok(response
        .entries
        .into_iter()
        .filter_map(|entry| entry.key.strip_prefix(PREFIX).map(str::to_owned))
        .collect())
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
    let previous = read(host, session_id).await;
    let Ok(list) = fetch(host, config, session_id).await else {
        return false;
    };
    if list.session_id != session_id
        || same(&previous, &list)
        || !same(&previous, &read(host, session_id).await)
    {
        return false;
    }
    save(host, &list).await;
    true
}

fn same(a: &FollowUpListRes, b: &FollowUpListRes) -> bool {
    a.paused == b.paused && a.items == b.items
}

pub(crate) async fn refresh_one(host: &impl Host, session_id: &str) {
    if let Ok(config) = api::load_config(host).await
        && refresh(host, &config, session_id).await
    {
        let _ = host
            .emit(
                topics::UI_UPDATED,
                json!({
                    "kind": "sync_pull", "id": RUNTIME_ID, "session_id": session_id,
                    "action": "followups"
                }),
            )
            .await;
    }
    if read(host, session_id)
        .await
        .items
        .iter()
        .any(|item| item.mode == nacho_contracts::agent::FollowUpMode::Steer)
        && store::get::<Value, _>(host, "loop_status", session_id)
            .await
            .ok()
            .flatten()
            .is_some_and(|status| status["running"] == true)
    {
        schedule(host, session_id, 1000).await;
    }
}

async fn is_running<H: Host>(host: &H, session_id: &str) -> bool {
    store::get::<Value, _>(host, "loop_status", session_id)
        .await
        .ok()
        .flatten()
        .is_some_and(|status| status["running"] == true)
}

pub(crate) async fn refresh_cached<H: Host>(host: &H, config: &CloudflareConfig) {
    let Ok(mut sessions) = cached_sessions(host).await else {
        return;
    };
    if let Some(selected) = selected_session(host).await
        && !sessions.iter().any(|session| session == &selected)
        && is_running(host, &selected).await
    {
        sessions.push(selected);
    }
    let mut changed = false;
    for session_id in sessions {
        changed |= refresh(host, config, &session_id).await;
    }
    if changed {
        let _ = host
            .emit(
                topics::UI_UPDATED,
                json!({ "kind": "sync_pull", "id": RUNTIME_ID, "action": "followups" }),
            )
            .await;
    }
}

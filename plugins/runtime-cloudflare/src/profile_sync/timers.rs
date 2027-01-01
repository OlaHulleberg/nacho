use super::*;
use crate::manifest::ID;

const PUSH: &str = "runtime_cloudflare.profile_sync_push";
pub(super) const PULL: &str = "runtime_cloudflare.profile_sync_pull";
pub(crate) const RECONCILE: &str = "runtime_cloudflare.profile_sync_reconcile";
pub(super) const ACCOUNT_RETRY: &str = "runtime_cloudflare.account_retry";
pub(super) const TURN_RETRY: &str = "runtime_cloudflare.turn_retry";
pub(crate) const TOPICS: [&str; 9] = [
    topics::FOLLOWUPS_UPDATED,
    nacho_contracts::file_store::OUTPUT_CHANGES,
    topics::UI_UPDATED,
    topics::GITHUB_UPDATED,
    PUSH,
    PULL,
    RECONCILE,
    ACCOUNT_RETRY,
    TURN_RETRY,
];

pub(crate) fn watch_topic() -> String {
    format!("{}{}", topics::HTTP_WATCH_PREFIX, ID)
}

#[cfg(feature = "native")]
pub(crate) fn serialized(topic: &str, data: &Value) -> bool {
    matches!(topic, PUSH | PULL | RECONCILE | ACCOUNT_RETRY | TURN_RETRY)
        || topic == watch_topic() && !(data["key"] == "turn" && data["kind"] == "open")
}

pub(crate) fn enabled(c: &CloudflareConfig) -> bool {
    c.enrolled() && state_key(c).is_ok()
}

pub(super) async fn schedule(host: &impl Host, topic: &str, delay_ms: u64) {
    let id = if delay_ms == 100 {
        format!("{topic}.urgent")
    } else {
        topic.into()
    };
    let _ = host
        .call(
            services::TIMER,
            "schedule",
            json!({
                "owner_plugin_id":ID,"topic":topic,"delay_ms":delay_ms,"timer_id":id
            }),
        )
        .await;
}

pub(crate) async fn schedule_pull(host: &impl Host, c: &CloudflareConfig) {
    if enabled(c) {
        let delay = if watch::connected(host).await {
            60_000
        } else {
            30_000
        };
        schedule(host, PULL, delay).await;
    }
}

pub(super) async fn schedule_reconcile(host: &impl Host, c: &CloudflareConfig) {
    if enabled(c) {
        schedule(host, RECONCILE, 250).await;
    }
}

pub(crate) async fn cancel(host: &impl Host) {
    watch::stop(host).await;
    let _ = host
        .call(
            services::TIMER,
            "cancel_owner",
            json!({"owner_plugin_id":ID}),
        )
        .await;
}

async fn new_assignment(host: &impl Host, c: &CloudflareConfig) -> Result<bool, HostError> {
    let state = baseline(host, c).await?;
    Ok(collections::list(host, "runtime_threads")
        .await?
        .iter()
        .any(|(id, owner)| {
            owner == RUNTIME_ID && !state.hashes.contains_key(&format!("thread:{id}"))
        }))
}

fn ignore_event(topic: &str, kind: &str) -> bool {
    let ignored_ui = topic == topics::UI_UPDATED
        && matches!(
            kind,
            "stream" | "exec_stream" | "status" | "sync_pull"
        );
    ignored_ui || (!TOPICS.contains(&topic) && topic != watch_topic())
}

async fn handle_update(host: &impl Host, config: &CloudflareConfig, topic: &str, kind: &str) {
    if topic == topics::UI_UPDATED && !host.independent_selection() {
        if matches!(kind, "state" | "retry_history") {
            let _ = replay::catch_up_selected(host, config, kind == "retry_history").await;
            crate::followups_cache::selected(host, false).await;
        }
        let _ = watch::reconcile(host, config).await;
    }
    let urgent = kind == "runtimes" && new_assignment(host, config).await.unwrap_or_default();
    schedule(host, PUSH, if urgent { 100 } else { 2_000 }).await;
}

pub(crate) async fn event(host: &impl Host, topic: &str, data: &Value) {
    let kind = data["kind"].as_str().unwrap_or_default();
    if ignore_event(topic, kind) {
        return;
    }
    let Ok(config) = api::load_config(host).await else {
        return;
    };
    if topic == topics::UI_UPDATED && kind == "stream_event" {
        if !config.followups_push()
            && let Some(sid) = data["session_id"].as_str()
        {
            crate::followups_cache::refresh_if_nonempty(host, sid).await;
        }
        return;
    }
    if !enabled(&config) {
        return;
    }
    match topic {
        nacho_contracts::file_store::OUTPUT_CHANGES => {
            schedule(host, PUSH, 100).await;
        }
        PULL => {
            let _ = run_background(host, &config).await;

            schedule_pull(host, &config).await;
        }
        RECONCILE => {
            let _ = reconcile_background(host, &config).await;
        }
        PUSH => {
            let _ = sync(host, &config, SyncMode::PushOnly).await;
        }
        ACCOUNT_RETRY | TURN_RETRY => {
            let _ = watch::retry(host, &config, topic).await;
        }
        topics::UI_UPDATED | topics::GITHUB_UPDATED => {
            handle_update(host, &config, topic, kind).await;
        }
        _ => {
            let _ = watch::event(host, &config, data).await;
        }
    }
}

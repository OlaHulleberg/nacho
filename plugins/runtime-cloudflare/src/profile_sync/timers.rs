use super::*;
use crate::manifest::ID;

const PUSH: &str = "runtime_cloudflare.profile_sync_push";
const PULL: &str = "runtime_cloudflare.profile_sync_pull";
pub(crate) const TOPICS: [&str; 4] = [topics::UI_UPDATED, topics::GITHUB_UPDATED, PUSH, PULL];

#[cfg(feature = "native")]
pub(crate) fn is_timer(topic: &str) -> bool {
    matches!(topic, PUSH | PULL)
}

pub(crate) fn enabled(c: &CloudflareConfig) -> bool {
    (c.device_id.is_some() || c.worker_api >= 6) && c.api_token.is_some() && state_key(c).is_ok()
}

async fn schedule(host: &impl Host, topic: &str, delay_ms: u64) {
    let _ = host
        .call(
            services::TIMER,
            "schedule",
            json!({
                "owner_plugin_id":ID,"topic":topic,"delay_ms":delay_ms,"timer_id":topic
            }),
        )
        .await;
}

pub(crate) async fn schedule_pull(host: &impl Host, c: &CloudflareConfig) {
    if enabled(c) {
        schedule(host, PULL, 30_000).await;
    }
}

pub(crate) async fn cancel(host: &impl Host) {
    let _ = host
        .call(
            services::TIMER,
            "cancel_owner",
            json!({"owner_plugin_id":ID}),
        )
        .await;
}

pub(crate) async fn event(host: &impl Host, topic: &str) {
    if !TOPICS.contains(&topic) {
        return;
    }
    let Ok(config) = api::load_config(host).await else {
        return;
    };
    if !enabled(&config) {
        return;
    }
    match topic {
        PULL => {
            let _ = run(host, &config).await;
            schedule_pull(host, &config).await;
        }
        PUSH => {
            let _ = sync(host, &config, false).await;
        }
        _ => schedule(host, PUSH, 2_000).await,
    }
}

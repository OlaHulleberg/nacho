use crate::{
    api, coordinator,
    host::{Host, HostError, call_void},
    manifest::{AUTO_CHECK_TOPIC, ID, PERIODIC_TOPIC, QUEUE_TOPIC, RETRY_TOPIC},
};
use nacho_contracts::{services, timer::ScheduleTimerReq, topics};
use serde_json::Value;

async fn schedule<H: Host>(host: &H, topic: &str, delay_ms: u64) -> Result<(), HostError> {
    let req = ScheduleTimerReq {
        timer_id: Some(format!("{ID}.{topic}")),
        delay_ms,
        topic: topic.into(),
        payload: Value::Null,
        owner_plugin_id: ID.into(),
    };
    call_void(host, services::TIMER, "schedule", &req).await
}

async fn periodic<H: Host>(host: &H) {
    let jitter = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .subsec_nanos()
        % 5_001;
    let _ = schedule(host, PERIODIC_TOPIC, 60_000 + u64::from(jitter)).await;
}

pub(crate) async fn start<H: Host>(host: &H) {
    let _ = schedule(host, AUTO_CHECK_TOPIC, 500).await;
    periodic(host).await;
    if !host.live().view().pending.is_empty() {
        let _ = wake_queue(host, 250).await;
    }
}

pub(crate) async fn event<H: Host>(host: &H, topic: &str) -> Result<(), HostError> {
    match topic {
        topics::AGENT_DONE => {
            wake_retry(host, 350).await;
            api::emit_updated(host).await;
        }
        QUEUE_TOPIC => coordinator::drain(host).await?,
        RETRY_TOPIC => {
            host.live().view().retry_scheduled = false;
            coordinator::run(host, coordinator::Mode::Retry).await?;
        }
        AUTO_CHECK_TOPIC | PERIODIC_TOPIC => {
            if topic == PERIODIC_TOPIC {
                periodic(host).await;
            }
            let mode = if topic == AUTO_CHECK_TOPIC {
                coordinator::Mode::Startup
            } else {
                coordinator::Mode::Automatic
            };
            coordinator::run(host, mode).await?;
        }
        _ => {}
    }
    Ok(())
}

pub(crate) async fn wake_queue<H: Host>(host: &H, delay_ms: u64) -> Result<(), HostError> {
    schedule(host, QUEUE_TOPIC, delay_ms).await
}

pub(crate) async fn postpone<H: Host>(host: &H) {
    let _ = schedule(host, AUTO_CHECK_TOPIC, 30_000).await;
}

pub(crate) async fn retry<H: Host>(host: &H, delay: u64) {
    schedule_retry(host, delay, false).await;
}

pub(crate) async fn wake_retry<H: Host>(host: &H, delay: u64) {
    schedule_retry(host, delay, true).await;
}

async fn schedule_retry<H: Host>(host: &H, delay: u64, force: bool) {
    let queue = {
        let mut v = host.live().view();
        let queue = !v.deferred.is_empty() && (force || !v.retry_scheduled);
        v.retry_scheduled |= queue;
        queue
    };
    if queue && schedule(host, RETRY_TOPIC, delay).await.is_err() {
        host.live().view().retry_scheduled = false;
    }
}

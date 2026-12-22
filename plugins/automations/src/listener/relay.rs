use nacho_contracts::timer::ScheduleTimerReq;

use super::*;
use crate::host::call_void;

pub(crate) const POLL: &str = "automations.relay";

pub(super) async fn schedule(
    host: &impl Host,
    item: &Listener,
    delay_ms: u64,
) -> Result<(), HostError> {
    if !item.local || !item.enabled || item.exhausted(host.now_ms()) {
        return Ok(());
    }
    let timer = ScheduleTimerReq {
        timer_id: Some(format!("relay:{}", item.id)),
        delay_ms,
        topic: POLL.into(),
        payload: json!({"id":item.id}),
        owner_plugin_id: crate::manifest::ID.into(),
    };
    call_void(host, services::TIMER, "schedule", &timer).await
}

pub(crate) async fn poll(host: &impl Host, id: &str) -> Result<(), HostError> {
    let Some(item) = load(host, id).await? else {
        return Ok(());
    };
    if !item.enabled || !item.local || item.exhausted(host.now_ms()) {
        return Ok(());
    }
    let result = drain(host, &item).await;
    let delay = match result {
        Ok(true) => 500,
        Ok(false) => 15_000,
        Err(_) => 60_000,
    };
    schedule(host, &item, delay).await?;
    result.map(|_| ())
}

async fn drain(host: &impl Host, item: &Listener) -> Result<bool, HostError> {
    let mut query = json!({"id":item.id,"session":item.target_session_id});
    let response = host
        .call(services::GITHUB, "pull_hook", query.clone())
        .await?;
    if response["request"].is_null() {
        return Ok(false);
    }
    let req: webhook::Request = decode(response["request"].clone())?;
    if req.id != item.id || req.session != item.target_session_id {
        return Err(conflict());
    }
    let status = receive(host, req).await?;
    if matches!(status, 202 | 204 | 400 | 422) {
        query["ack"] = response["receipt"].clone();
        host.call(services::GITHUB, "pull_hook", query).await?;
        return Ok(true);
    }
    Ok(false)
}

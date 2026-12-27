use super::{Mode, execute};
use crate::host::{Host, HostError};
use crate::{api, manifest::QUEUE_TOPIC, schedule};
use serde_json::Value;

pub(crate) async fn run<H: Host>(host: &H, mode: Mode) -> Result<Value, HostError> {
    let idle_queue = host.live().view().pending.is_empty();
    if idle_queue && let Some(guard) = host.live().try_start()? {
        host.live().view().queue_error = None;
        let result = execute(host, mode).await;
        drop(guard);
        finish(host).await;
        return result;
    }
    enqueue(host, mode).await?;
    Ok(Value::String("Update queued.".into()))
}

pub(crate) async fn enqueue<H: Host>(host: &H, mode: Mode) -> Result<(), HostError> {
    host.live().edit_pending(|pending| {
        if !pending.contains(&mode) {
            pending.push_back(mode.clone());
        }
    })?;
    if schedule::wake_queue(host, 250).await.is_err() {
        host.emit(QUEUE_TOPIC, Value::Null).await?;
    }
    api::emit_updated(host).await;
    Ok(())
}

pub(crate) async fn drain<H: Host>(host: &H) -> Result<(), HostError> {
    if host.live().view().pending.is_empty() {
        return Ok(());
    }
    let Some(guard) = host.live().try_start()? else {
        let _ = schedule::wake_queue(host, 1_000).await;
        return Ok(());
    };
    let Some(mode) = host.live().view().pending.front().cloned() else {
        return Ok(());
    };
    host.live().edit_pending(|pending| {
        pending.pop_front();
    })?;
    if !host.live().view().pending.is_empty() {
        let _ = schedule::wake_queue(host, 1_000).await;
    }
    if let Err(error) = execute(host, mode).await
        && !matches!(error.code.as_str(), "stale" | "inline_install")
    {
        host.live().view().queue_error = Some(error.message);
    }
    drop(guard);
    finish(host).await;
    Ok(())
}

async fn finish<H: Host>(host: &H) {
    if !host.live().view().pending.is_empty() {
        let _ = host.emit(QUEUE_TOPIC, Value::Null).await;
    }
    if !host.live().view().deferred.is_empty() {
        schedule::retry(host, 5_000).await;
    }
    api::emit_updated(host).await;
}

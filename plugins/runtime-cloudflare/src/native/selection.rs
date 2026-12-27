use super::*;
use crate::{manifest::RUNTIME_ID, profile_sync::window, store};
use nacho_contracts::{session::SessionEventSyncPhase, topics};
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) async fn run(
    host: Arc<impl Host + Send + 'static>,
    mut changes: tokio::sync::watch::Receiver<u64>,
    active: Arc<AtomicBool>,
) {
    loop {
        changes.borrow_and_update();
        active.store(true, Ordering::Release);
        let changed = tokio::select! {
            result = changes.changed() => Some(result),
            _ = selected(&*host, &active) => None,
        };
        active.store(false, Ordering::Release);
        if matches!(changed, Some(Err(_))) {
            break;
        }
        if changed.is_none() && changes.changed().await.is_err() {
            break;
        }
    }
}

async fn selected(host: &impl Host, active: &AtomicBool) -> Result<(), HostError> {
    let studio = store::get::<Value, _>(host, "ui_state", "studio")
        .await?
        .unwrap_or_default();
    if let Some(id) = studio["selected_session_id"].as_str()
        && store::get::<String, _>(host, "runtime_threads", id)
            .await?
            .as_deref()
            == Some(RUNTIME_ID)
    {
        fetch_with_retry(host, id).await?;
        host.emit(
            topics::UI_UPDATED,
            json!({"kind":"sync_pull","id":RUNTIME_ID,"session_id":id}),
        )
        .await?;
    }
    active.store(false, Ordering::Release);
    let c = api::load_config(host).await?;
    crate::followups_cache::selected(host, false).await;
    window::reconcile(host, &c).await
}

async fn fetch_with_retry(host: &impl Host, id: &str) -> Result<(), HostError> {
    for delay in [0, 400, 1200] {
        if delay > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
        }
        if let Ok(c) = api::load_config(host).await
            && window::fetch(host, &c, id).await.is_ok()
        {
            return Ok(());
        }
    }

    window::update(host, id, None, None, Some(SessionEventSyncPhase::Failed)).await?;
    Ok(())
}

use super::*;

pub(crate) const WAKE: &str = "orchestration.wake_parent";
pub(crate) const RECONCILE: &str = "orchestration.reconcile";

async fn arm(host: &impl Host, id: String, topic: &str, delay: u64, payload: Value) {
    let key = format!("timer:{id}");
    let now = host.now_ms();
    let Ok(old) = store::meta(host, &key).await else {
        return;
    };
    if now > 0
        && old
            .as_ref()
            .and_then(Value::as_u64)
            .is_some_and(|due| due > now && due <= now + 30_000)
    {
        return;
    }
    let due = json!(now + delay);
    if !store::compare_meta(host, &key, old, due.clone())
        .await
        .unwrap_or(false)
    {
        return;
    }
    let mut payload = payload;
    payload["due"] = due.clone();
    let req = json!({
        "timer_id": id,
        "delay_ms": delay,
        "topic": topic,
        "payload": payload,
        "owner_plugin_id": crate::manifest::ID
    });
    if host.call(services::TIMER, "schedule", req).await.is_err() {
        let _ = store::remove_meta(host, &key, due).await;
    }
}

pub(crate) async fn restore(host: &impl Host) {
    if store::list_tasks(host).await.is_ok_and(|tasks| {
        tasks.iter().any(|task| {
            store::is_active(task.work_state)
                || (!task.delivered && task.work_state != WorkState::Cancelled)
        })
    }) {
        let key = "timer:orchestration-reconcile";
        if let Ok(Some(old)) = store::meta(host, key).await {
            let _ = store::remove_meta(host, key, old).await;
        }
        reconcile(host).await;
    }
}

pub(crate) async fn channel(host: &impl Host, id: &str) {
    arm(
        host,
        format!("channel-wake:{id}"),
        WAKE,
        10_000,
        json!({"channel_session":id}),
    )
    .await;
}

pub(crate) async fn reconcile(host: &impl Host) {
    arm(
        host,
        "orchestration-reconcile".into(),
        RECONCILE,
        5000,
        json!({}),
    )
    .await;
}

pub(super) async fn wake(host: &impl Host, parent: &str, attempt: usize) {
    let delay = [250, 1000, 5000, 15000, 30000][attempt.min(4)];
    arm(
        host,
        format!("orchestration-wake:{parent}"),
        WAKE,
        delay,
        json!({"parent":parent,"attempt":attempt+1}),
    )
    .await;
}

pub(super) fn spawn(host: &impl Host, parent: &str) -> bool {
    host.can_spawn()
        && host.spawn_call(
            services::ORCHESTRATION.into(),
            "_wake_parent".into(),
            json!(parent),
        )
}

async fn fired(host: &impl Host, id: &str, payload: &Value) {
    if let Some(due) = payload["due"].as_u64() {
        let _ = store::compare_meta(host, &format!("timer:{id}"), Some(json!(due)), json!(0)).await;
    }
}

pub(crate) async fn handle(host: &impl Host, topic: &str, value: &Value) -> bool {
    match topic {
        RECONCILE => {
            fired(host, "orchestration-reconcile", value).await;
            if reconcile_pending(host).await.is_err() {
                reconcile(host).await;
            }
        }
        WAKE if value["channel_session"].is_string() => check_channel(host, value).await,
        WAKE => {
            if let Some(parent) = value["parent"].as_str()
                && !matches!(store::load_pending_wakeups(host,parent).await,Ok(entries) if entries.is_empty())
            {
                fired(host, &format!("orchestration-wake:{parent}"), value).await;
                wake(
                    host,
                    parent,
                    value["attempt"].as_u64().unwrap_or(1) as usize,
                )
                .await;
                spawn(host, parent);
            }
        }
        _ => return false,
    }
    true
}

async fn check_channel(host: &impl Host, value: &Value) {
    let id = value["channel_session"].as_str().unwrap_or_default();
    fired(host, &format!("channel-wake:{id}"), value).await;
    if mailbox::recover(host, id).await.unwrap_or(false) {
        channel(host, id).await;
    }
}

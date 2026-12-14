use super::*;
use collections::list;

pub(super) fn cursor_key(base: &str, id: &str) -> String {
    json!([
        format!("{}/sessions/{id}/events", base.trim_end_matches('/')),
        id
    ])
    .to_string()
}

pub(super) async fn cursor(
    host: &impl Host,
    base: &str,
    id: &str,
) -> Result<Option<u64>, HostError> {
    store::get(host, "remote_event_cursor", &cursor_key(base, id)).await
}

pub(super) async fn migrate(
    host: &impl Host,
    state: &mut Baseline,
    c: &CloudflareConfig,
) -> Result<(), HostError> {
    if !state.source.is_empty() && state.source != c.worker_url {
        for (id, runtime) in list(host, "runtime_threads").await? {
            if runtime != RUNTIME_ID {
                continue;
            }
            let previous = cursor(host, &state.source, &id).await?.unwrap_or_default();
            if previous > cursor(host, &c.worker_url, &id).await?.unwrap_or_default() {
                store::put(
                    host,
                    "remote_event_cursor",
                    &cursor_key(&c.worker_url, &id),
                    &previous,
                )
                .await?;
            }
        }
    }
    state.source = c.worker_url.clone();
    Ok(())
}

pub(super) async fn pending(
    host: &impl Host,
    c: &CloudflareConfig,
    state: &mut Baseline,
    eager: bool,
) -> Result<(), HostError> {
    if state.replay.is_empty() {
        return Ok(());
    }
    let mut pending: Vec<_> = state
        .replay
        .iter()
        .map(|(id, (time, _))| (*time, id.clone()))
        .collect();
    pending.sort_unstable_by(|a, b| b.cmp(a));
    let mut ids: Vec<_> = pending
        .into_iter()
        .take(if eager { 5 } else { 0 })
        .map(|(_, id)| id)
        .collect();
    let studio = store::get::<Value, _>(host, "ui_state", "studio")
        .await?
        .unwrap_or_default();
    if let Some(id) = studio["selected_session_id"]
        .as_str()
        .filter(|id| state.replay.contains_key(*id))
    {
        ids.push(id.into());
    }
    for id in ids {
        let Some((_, last)) = state.replay.get(&id) else {
            continue;
        };
        if cursor(host, &c.worker_url, &id).await?.unwrap_or_default() >= *last
            || catch_up(host, c, &id).await.is_ok()
        {
            state.replay.remove(&id);
        }
    }
    Ok(())
}

pub(super) async fn catch_up(
    host: &impl Host,
    c: &CloudflareConfig,
    id: &str,
) -> Result<(), HostError> {
    let before = store::get::<Value, _>(host, "sessions", id).await?;
    api::sync_remote_events(host, c, id).await?;
    let Some(before) = before else { return Ok(()) };
    let Some(after) = store::get::<Value, _>(host, "sessions", id).await? else {
        return Ok(());
    };
    let mut restored = after.clone();
    restored["updated_at_ms"] = before["updated_at_ms"].clone();
    if restored == before && before != after {
        let req = json!({"namespace":"sessions","key":id,"expected":after,"value":before});
        host.call(services::STORAGE, "kv_compare_put", req).await?;
    }
    Ok(())
}

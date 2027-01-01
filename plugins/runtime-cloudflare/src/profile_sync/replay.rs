use super::*;
use collections::list;
use nacho_contracts::session::SessionEventSyncPhase;

pub(super) fn events_url(base: &str, root_id: &str) -> String {
    format!(
        "{}/sessions/{root_id}/events",
        base.trim_end_matches('/')
    )
}

pub(super) fn cursor_key(base: &str, root_id: &str, id: &str) -> String {
    json!([events_url(base, root_id), id]).to_string()
}

pub(super) async fn cursor(
    host: &impl Host,
    base: &str,
    root_id: &str,
    id: &str,
) -> Result<Option<u64>, HostError> {
    store::get(host, "remote_event_cursor", &cursor_key(base, root_id, id)).await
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
            let root = crate::profile_sync::root_session_id(host, &id).await?;
            let previous = cursor(host, &state.source, &root, &id).await?.unwrap_or_default();
            let next = cursor(host, &c.worker_url, &root, &id).await?.unwrap_or_default();
            if previous > next {
                store::put(
                    host,
                    "remote_event_cursor",
                    &cursor_key(&c.worker_url, &root, &id),
                    &previous,
                )
                .await?;
            }
        }
    }
    state.source = c.worker_url.clone();
    Ok(())
}

pub(super) async fn catch_up_selected(
    host: &impl Host,
    c: &CloudflareConfig,
    force_probe: bool,
) -> Result<(), HostError> {
    let mut state = baseline(host, c).await?;
    let mut fetched = false;
    if !state.replay.is_empty() {
        let before_len = state.replay.len();
        pending(host, c, &mut state, false).await?;
        if state.replay.len() != before_len {
            fetched = true;
            store::put(host, NAMESPACE, &state_key(c)?, &state).await?;
            emit_pull(host).await?;
        }
    }
    if !fetched {
        let _ = probe_selected(host, c, force_probe).await;
    }
    Ok(())
}

pub(super) async fn probe_selected(
    host: &impl Host,
    c: &CloudflareConfig,
    force: bool,
) -> Result<(), HostError> {
    if host.independent_selection() {
        return Ok(());
    }
    let studio = store::get::<Value, _>(host, "ui_state", "studio")
        .await?
        .unwrap_or_default();
    let Some(id) = studio["selected_session_id"]
        .as_str()
        .filter(|s| !s.is_empty())
    else {
        return Ok(());
    };
    if store::get::<String, _>(host, "runtime_threads", id)
        .await?
        .as_deref()
        != Some(RUNTIME_ID)
    {
        return Ok(());
    }
    let last_probed = store::get::<String, _>(host, NAMESPACE, "sync_probe_selected").await?;
    if !force && last_probed.as_deref() == Some(id) {
        return Ok(());
    }
    let _ = store::put_ephemeral(host, NAMESPACE, "sync_probe_selected", &id).await;
    let root = root_session_id(host, id).await?;
    let prev = cursor(host, &c.worker_url, &root, id)
        .await?
        .unwrap_or_default();
    let next = delta(host, c, &root, id).await?;
    if next > prev {
        window::update(host, id, Some(next), None, Some(SessionEventSyncPhase::Ready)).await?;
        emit_pull(host).await?;
    }
    Ok(())
}

async fn restore_updated_at(
    host: &impl Host,
    id: &str,
    before: Option<&Value>,
    after: Option<&Value>,
) -> Result<(), HostError> {
    let (Some(before), Some(after)) = (before, after) else {
        return Ok(());
    };
    let mut restored = after.clone();
    restored["updated_at_ms"] = before["updated_at_ms"].clone();
    if restored == *before && before != after {
        let req = json!({"namespace":"sessions","key":id,"expected":after,"value":before});
        host.call(services::STORAGE, "kv_compare_put", req).await?;
    }
    Ok(())
}

pub(super) async fn pending(
    host: &impl Host,
    c: &CloudflareConfig,
    state: &mut Baseline,
    manual: bool,
) -> Result<(), HostError> {
    if state.replay.is_empty() {
        return Ok(());
    }
    let studio = store::get::<Value, _>(host, "ui_state", "studio")
        .await?
        .unwrap_or_default();
    let Some(id) = studio["selected_session_id"].as_str() else {
        return Ok(());
    };
    let Some((_, head)) = state.replay.get(id) else {
        return Ok(());
    };
    let root = root_session_id(host, id).await?;
    let current = cursor(host, &c.worker_url, &root, id).await?.unwrap_or_default();
    if current >= *head {
        state.replay.remove(id);
    } else if manual || !host.independent_selection() {
        if window::fetch(host, c, id).await.is_ok() {
            state.replay.remove(id);
        } else {
            window::update(host, id, None, None, Some(SessionEventSyncPhase::Failed)).await?;
        }
        emit_pull(host).await?;
    }
    Ok(())
}

async fn session_kv_snapshot(
    host: &impl Host,
    root: &str,
    ids: &[String],
) -> std::collections::BTreeMap<String, Value> {
    let mut out = std::collections::BTreeMap::new();
    for id in std::iter::once(root).chain(ids.iter().map(String::as_str)) {
        if out.contains_key(id) {
            continue;
        }
        if let Ok(Some(value)) = store::get::<Value, _>(host, "sessions", id).await {
            out.insert(id.to_owned(), value);
        }
    }
    out
}

async fn catch_up_root(
    host: &impl Host,
    c: &CloudflareConfig,
    root: &str,
    ids: &[String],
) -> Result<(), HostError> {
    let before = session_kv_snapshot(host, root, ids).await;
    api::sync_remote_events(host, c, root).await?;
    let after = session_kv_snapshot(host, root, ids).await;
    restore_updated_at(host, root, before.get(root), after.get(root)).await?;
    for id in ids {
        restore_updated_at(host, id, before.get(id), after.get(id)).await?;
    }
    Ok(())
}

pub(super) async fn catch_up(
    host: &impl Host,
    c: &CloudflareConfig,
    id: &str,
) -> Result<(), HostError> {
    let root = crate::profile_sync::root_session_id(host, id).await?;
    catch_up_root(host, c, &root, &[id.to_owned()]).await
}

pub(super) async fn delta(
    host: &impl Host,
    c: &CloudflareConfig,
    root: &str,
    id: &str,
) -> Result<u64, HostError> {
    let before = store::get::<Value, _>(host, "sessions", id).await?;
    let req = json!({
        "session_id": root,
        "only_session_id": id,
        "url": events_url(&c.worker_url, root),
        "headers": api::auth_headers(c)
    });
    let response = host.call(services::HTTP, "replay_session", req).await?;
    let after = store::get::<Value, _>(host, "sessions", id).await?;
    restore_updated_at(host, id, before.as_ref(), after.as_ref()).await?;
    Ok(response["cursor"].as_u64().unwrap_or_default())
}

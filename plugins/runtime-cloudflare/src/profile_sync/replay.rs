use super::*;
use collections::list;
use nacho_contracts::http::SessionReplayReq;
use nacho_contracts::protocol::ParallelCall;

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

async fn candidate_ids(
    host: &impl Host,
    state: &Baseline,
    eager: bool,
) -> Result<Vec<String>, HostError> {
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
        .filter(|id| state.replay.contains_key(*id) && !ids.iter().any(|existing| existing == id))
    {
        ids.push(id.into());
    }
    Ok(ids)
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

fn replay_call(c: &CloudflareConfig, root_id: &str) -> Result<ParallelCall, HostError> {
    let req = SessionReplayReq {
        session_id: root_id.to_owned(),
        url: events_url(&c.worker_url, root_id),
        headers: api::auth_headers(c),
    };
    Ok(ParallelCall {
        service: services::HTTP.to_owned(),
        method: "replay_session".to_owned(),
        input: crate::host::encode(&req)?,
    })
}

async fn replay_parallel(
    host: &impl Host,
    c: &CloudflareConfig,
    state: &mut Baseline,
    roots: &[String],
) -> Result<bool, HostError> {
    let calls: Vec<ParallelCall> = roots
        .iter()
        .map(|root| replay_call(c, root))
        .collect::<Result<_, _>>()?;
    let before = list(host, "sessions").await?;
    let Ok(results) = call_json::<_, _, Vec<Result<Value, String>>>(
        host,
        services::KERNEL_CONTROL,
        "call_parallel",
        &calls,
    )
    .await
    else {
        return Ok(false);
    };
    if results.len() != roots.len() {
        return Ok(false);
    }
    let succeeded: std::collections::BTreeSet<&str> = roots
        .iter()
        .zip(results.iter())
        .filter_map(|(root, result)| result.is_ok().then_some(root.as_str()))
        .collect();
    let after = list(host, "sessions").await?;
    for root in &succeeded {
        restore_updated_at(host, root, before.get(*root), after.get(*root)).await?;
    }
    let pending: Vec<String> = state.replay.keys().cloned().collect();
    let cursors = list(host, "remote_event_cursor").await?;
    for id in pending {
        let root = crate::profile_sync::root_session_id(host, &id).await?;
        if !succeeded.contains(root.as_str()) {
            continue;
        }
        restore_updated_at(host, &id, before.get(&id), after.get(&id)).await?;
        let target = state.replay.get(&id).map(|(_, last)| *last).unwrap_or_default();
        let current = cursors
            .get(&cursor_key(&c.worker_url, &root, &id))
            .and_then(Value::as_u64)
            .unwrap_or_default();
        if current >= target {
            state.replay.remove(&id);
        }
    }
    Ok(true)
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
    let ids = candidate_ids(host, state, eager).await?;
    if ids.is_empty() {
        return Ok(());
    }
    let cursors = list(host, "remote_event_cursor").await?;
    let mut groups: Vec<(String, Vec<String>)> = Vec::new();
    for id in ids {
        let Some((_, last)) = state.replay.get(&id) else {
            continue;
        };
        let root = crate::profile_sync::root_session_id(host, &id).await?;
        let current = cursors
            .get(&cursor_key(&c.worker_url, &root, &id))
            .and_then(Value::as_u64)
            .unwrap_or_default();
        if current >= *last {
            state.replay.remove(&id);
        } else if let Some((_, ids)) = groups.iter_mut().find(|(existing, _)| *existing == root) {
            ids.push(id);
        } else {
            groups.push((root, vec![id]));
        }
    }
    if groups.is_empty() {
        return Ok(());
    }
    let roots: Vec<String> = groups.iter().map(|(root, _)| root.clone()).collect();
    if roots.len() > 1 && replay_parallel(host, c, state, &roots).await? {
        return Ok(());
    }
    for (root, ids) in groups {
        if catch_up_root(host, c, &root, &ids).await.is_ok() {
            for id in ids {
                state.replay.remove(&id);
            }
        }
    }
    Ok(())
}

async fn catch_up_root(
    host: &impl Host,
    c: &CloudflareConfig,
    root: &str,
    ids: &[String],
) -> Result<(), HostError> {
    let before = list(host, "sessions").await?;
    api::sync_remote_events(host, c, root).await?;
    let after = list(host, "sessions").await?;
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

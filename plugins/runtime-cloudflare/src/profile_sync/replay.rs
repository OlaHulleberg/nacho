use super::*;
use collections::list;
use nacho_contracts::http::SessionReplayReq;
use nacho_contracts::protocol::ParallelCall;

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

fn replay_call(c: &CloudflareConfig, id: &str) -> Result<ParallelCall, HostError> {
    let req = SessionReplayReq {
        session_id: id.to_owned(),
        url: api::worker_endpoint(c, id, "events"),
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
    ids: &[String],
) -> Result<bool, HostError> {
    let calls: Vec<ParallelCall> = ids
        .iter()
        .map(|id| replay_call(c, id))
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
    if results.len() != ids.len() {
        return Ok(false);
    }
    let after = list(host, "sessions").await?;
    for (id, result) in ids.iter().zip(results) {
        if result.is_ok() {
            let _ = restore_updated_at(host, id, before.get(id), after.get(id)).await;
            state.replay.remove(id);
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
    let mut to_replay = Vec::new();
    for id in ids {
        let Some((_, last)) = state.replay.get(&id) else {
            continue;
        };
        let current = cursors
            .get(&cursor_key(&c.worker_url, &id))
            .and_then(Value::as_u64)
            .unwrap_or_default();
        if current >= *last {
            state.replay.remove(&id);
        } else {
            to_replay.push(id);
        }
    }
    if to_replay.len() > 1 && replay_parallel(host, c, state, &to_replay).await? {
        return Ok(());
    }
    for id in to_replay {
        if catch_up(host, c, &id).await.is_ok() {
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
    let after = store::get::<Value, _>(host, "sessions", id).await?;
    restore_updated_at(host, id, before.as_ref(), after.as_ref()).await
}

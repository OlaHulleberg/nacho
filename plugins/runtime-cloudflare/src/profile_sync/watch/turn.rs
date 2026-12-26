use super::*;
use crate::cancel::local_writer;
use nacho_contracts::session::SessionMeta;
use std::collections::BTreeSet;

async fn status(host: &impl Host, id: &str) -> Result<Value, HostError> {
    Ok(store::get(host, "loop_status", id)
        .await?
        .unwrap_or_default())
}

async fn assigned(host: &impl Host, id: &str) -> Result<bool, HostError> {
    Ok(store::get::<String, _>(host, "runtime_threads", id)
        .await?
        .as_deref()
        == Some(RUNTIME_ID))
}

async fn update(host: &impl Host, id: &str, old: Value, running: bool) -> Result<bool, HostError> {
    let next = if running {
        let mut next = if old["running"] == true {
            old.clone()
        } else {
            json!({"running":true,"step":0})
        };
        next["owner"] = json!("remote");
        next
    } else {
        json!({"running":false,"step":0,"detail":null})
    };
    if next == old {
        return Ok(false);
    }
    let req = json!({"namespace":"loop_status","key":id,"expected":old,"value":next});
    let changed = host.call(services::STORAGE, "kv_compare_put", req).await? == true;
    if changed && !running {
        for ns in ["loop_stream", "exec_stream"] {
            store::delete(host, ns, id).await;
        }
    }
    Ok(changed)
}

fn watchable_owner(state: &Value) -> bool {
    state["owner"] == "remote" || state["owner"].is_null()
}

pub(super) async fn hint(host: &impl Host, id: &str, running: bool) -> Result<bool, HostError> {
    if !assigned(host, id).await? {
        return Ok(false);
    }
    let old = status(host, id).await?;
    if local_writer(host, id, &old).await {
        let key = format!("remote_pending:{id}");
        if running {
            store::put_ephemeral(host, NAMESPACE, &key, &true).await?;
        } else {
            store::delete(host, NAMESPACE, &key).await;
        }
        return Ok(false);
    }
    if old["owner"] == "local" && old["running"] == true {
        return Ok(false);
    }
    let root = crate::profile_sync::root_session_id(host, id).await?;
    let watched = Watch::read(host, TURN).await?.session.as_deref() == Some(root.as_str());
    if old["owner"] == "local" && !watched {
        return Ok(false);
    }
    if !running && old["running"] != true && old["owner"] != "remote" && !watched {
        return Ok(false);
    }
    update(host, id, old, running).await
}

pub(in crate::profile_sync) async fn apply_active(
    host: &impl Host,
    sessions: &Value,
) -> Result<bool, HostError> {
    let Some(ids) = sessions.as_array() else {
        return Ok(false);
    };
    let active: BTreeSet<_> = ids.iter().filter_map(Value::as_str).collect();
    let watched = Watch::read(host, TURN).await?.session;
    let mut changed = false;
    for (id, state) in collections::list(host, "loop_status").await? {
        let orphan_running = state["running"] == true && state["owner"].is_null();
        if (state["owner"] == "remote" || watched.as_ref() == Some(&id) || orphan_running)
            && !active.contains(id.as_str())
        {
            changed |= hint(host, &id, false).await?;
        }
    }
    for id in active {
        changed |= hint(host, id, true).await?;
    }
    Ok(changed)
}

async fn selected(host: &impl Host) -> Result<Option<String>, HostError> {
    let studio = store::get::<Value, _>(host, "ui_state", "studio")
        .await?
        .unwrap_or_default();
    let Some(mut id) = studio["selected_session_id"]
        .as_str()
        .filter(|_| studio["active_view"] == "chat")
        .map(str::to_owned)
    else {
        return Ok(None);
    };
    for _ in 0..8 {
        let Some(meta) = store::get::<SessionMeta, _>(host, "sessions", &id).await? else {
            break;
        };
        if !meta.is_subagent() {
            break;
        }
        let Some(parent) = meta.parent_session_id else {
            break;
        };
        id = parent;
    }
    Ok(Some(id))
}

async fn remote_running(host: &impl Host, id: &str) -> Result<bool, HostError> {
    let state = status(host, id).await?;
    Ok(state["running"] == true
        && watchable_owner(&state)
        && !local_writer(host, id, &state).await)
}

async fn descendants_running(host: &impl Host, root: &str) -> Result<bool, HostError> {
    for (id, state) in collections::list(host, "loop_status").await? {
        if id == root {
            continue;
        }
        let resolved = crate::profile_sync::root_session_id(host, &id).await?;
        if resolved != root
            || state["running"] != true
            || !watchable_owner(&state)
            || local_writer(host, &id, &state).await
        {
            continue;
        }
        return Ok(true);
    }
    Ok(false)
}

async fn desired(host: &impl Host) -> Result<Option<String>, HostError> {
    let Some(id) = selected(host).await? else {
        return Ok(None);
    };
    if !assigned(host, &id).await? {
        return Ok(None);
    }
    if remote_running(host, &id).await? || descendants_running(host, &id).await? {
        return Ok(Some(id));
    }
    Ok(None)
}

pub(in crate::profile_sync) async fn reconcile(
    host: &impl Host,
    c: &CloudflareConfig,
) -> Result<(), HostError> {
    attach(host, c, Watch::read(host, TURN).await?, false).await
}

pub(super) async fn remember(host: &impl Host, id: &str) -> Result<(), HostError> {
    let state = status(host, id).await?;
    if state["running"] == true
        && state["owner"].is_null()
        && assigned(host, id).await?
        && !local_writer(host, id, &state).await
    {
        update(host, id, state, true).await?;
    }
    Ok(())
}

pub(super) async fn attach(
    host: &impl Host,
    c: &CloudflareConfig,
    mut watch: Watch,
    retry: bool,
) -> Result<(), HostError> {
    let next = desired(host).await?;
    if next == watch.session {
        if !retry {
            return Ok(());
        }
    } else if let Some(old) = &watch.session {
        remember(host, old).await?;
        watch.stop(host, TURN).await;
        watch = Watch::default();
    }
    let Some(id) = next else { return Ok(()) };
    watch.session = Some(id.clone());
    watch
        .start(
            host,
            HttpWatchReq {
                key: TURN.into(),
                transport: HttpWatchTransport::Sse,
                url: api::worker_endpoint(c, &id, "turn/stream"),
                headers: api::auth_headers(c),
                session_id: Some(id),
                protocol: Some("nacho-turn".into()),
            },
        )
        .await
}

async fn finish_terminal(
    host: &impl Host,
    c: &CloudflareConfig,
    watch: &Watch,
    id: &str,
    caught_up: bool,
) -> Result<(), HostError> {
    if !caught_up {
        let _ = replay::catch_up(host, c, id).await;
    }
    if Watch::read(host, TURN).await?.generation == watch.generation {
        hint(host, id, false).await?;
        store::delete(host, NAMESPACE, "watch:turn").await;
        emit_pull(host).await?;
    }
    crate::followups_cache::refresh_if_nonempty(host, id).await;
    let _ = crate::decisions::reconcile_root(host, c, id).await;
    Ok(())
}

pub(super) async fn closed(
    host: &impl Host,
    c: &CloudflareConfig,
    watch: Watch,
    data: &Value,
) -> Result<(), HostError> {
    let Some(id) = watch.session.as_deref() else {
        return Ok(());
    };
    if data["status"] == 401 {
        store::delete(host, NAMESPACE, "watch:turn").await;
        api::report_http_status(host, c, 401).await;
        return Ok(());
    }
    if data["reason"] == "superseded" {
        store::delete(host, NAMESPACE, "watch:turn").await;
        return Ok(());
    }
    if matches!(data["terminal"].as_str(), Some("done" | "error" | "idle")) {
        finish_terminal(host, c, &watch, id, data["caught_up"] == true).await?;
    } else if desired(host).await? == watch.session {
        watch.backoff(host, TURN).await?;
    } else {
        remember(host, id).await?;
        store::delete(host, NAMESPACE, "watch:turn").await;
        reconcile(host, c).await?;
    }
    Ok(())
}

pub(crate) async fn adopt_orphaned(host: &impl Host, c: &CloudflareConfig, id: &str) {
    let _ = hint(host, id, true).await;
    let _ = reconcile(host, c).await;
}

pub(crate) async fn busy(host: &impl Host, c: &CloudflareConfig, id: &str) {
    store::delete(host, "loop_pending_user", id).await;
    if local_writer(host, id, &Value::Null).await
        || !api::load_config(host)
            .await
            .is_ok_and(|saved| saved.worker_url == c.worker_url && saved.device_id == c.device_id)
    {
        return;
    }
    store::delete(host, NAMESPACE, &format!("remote_pending:{id}")).await;
    let root = crate::profile_sync::root_session_id(host, id)
        .await
        .unwrap_or_else(|_| id.to_owned());
    if let Ok(watch) = Watch::read(host, TURN).await
        && watch.session.as_deref() == Some(root.as_str())
    {
        watch.stop(host, TURN).await;
    }
    mark_remote_running(host, id).await;
    let _ = reconcile(host, c).await;
    crate::followups_cache::refresh_if_nonempty(host, id).await;
    let _ = emit_pull(host).await;
}

async fn mark_remote_running(host: &impl Host, id: &str) {
    let mut running = json!({"owner":"remote","running":true,"step":0});
    if let Ok(old) = status(host, id).await
        && let Some(detail) = old["detail"]
            .as_str()
            .filter(|text| *text != "Starting in Cloud..." && *text != "Resuming in Cloud...")
    {
        running["detail"] = json!(detail);
    }
    let _ = store::put(host, "loop_status", id, &running).await;
}

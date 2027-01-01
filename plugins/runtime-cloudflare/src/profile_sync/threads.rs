use super::replay::cursor_key;
use super::*;
use collections::{list, write};
use nacho_contracts::session::SessionMeta;

pub(super) struct ThreadLookup {
    runtime_threads: Rows,
    sessions: Rows,
    cursors: Rows,
}

impl ThreadLookup {
    fn conflicts(&self, id: &str) -> bool {
        match self.runtime_threads.get(id) {
            Some(runtime) => *runtime != RUNTIME_ID,
            None => self.sessions.contains_key(id),
        }
    }

    fn cursor(&self, source: &str, id: &str) -> Option<u64> {
        let root = super::root_in_map(&self.sessions, id);
        self.cursors
            .get(&cursor_key(source, &root, id))
            .and_then(Value::as_u64)
    }
}

fn rank(row: &Value) -> u8 {
    match row["title_source"].as_str() {
        Some("manual") => 2,
        Some("auto") => 1,
        _ => 0,
    }
}

async fn sequence(
    host: &impl Host,
    state: &Baseline,
    cursors: &Rows,
    sessions: &Rows,
    id: &str,
) -> Result<u64, HostError> {
    let root = super::root_in_map(sessions, id);
    if let Some(seq) = cursors
        .get(&cursor_key(&state.source, &root, id))
        .and_then(Value::as_u64)
    {
        return Ok(seq);
    }
    if state.hashes.contains_key(&format!("thread:{id}")) {
        return Ok(0);
    }
    let req = json!({"stream":format!("session:{id}"),"limit":1});
    let tail = host.call(services::STORAGE, "log_tail", req).await?;
    let seq = tail["entries"][0]["seq"].as_u64().unwrap_or_default();
    if !state.hydrated && seq > 0 {
        let req = json!({"namespace":"remote_event_cursor","key":cursor_key(&state.source,&root,id),"value":seq,"expected":null});
        host.call(services::STORAGE, "kv_compare_put", req).await?;
    }
    Ok(seq)
}

pub(super) async fn snapshot(
    host: &impl Host,
    state: &Baseline,
    rows: &mut Rows,
) -> Result<(), HostError> {
    let _ = snapshot_with_lookup(host, state, rows).await?;
    Ok(())
}

pub(super) async fn snapshot_with_lookup(
    host: &impl Host,
    state: &Baseline,
    rows: &mut Rows,
) -> Result<ThreadLookup, HostError> {
    let sessions = list(host, "sessions").await?;
    let models = list(host, "thread_model").await?;
    let runtime_threads = list(host, "runtime_threads").await?;
    let cursors = list(host, "remote_event_cursor").await?;
    for (id, runtime) in &runtime_threads {
        if *runtime != RUNTIME_ID {
            continue;
        }
        let Some(meta) = sessions.get(id) else {
            continue;
        };
        let mut row = json!(decode::<SessionMeta>(meta.clone())?);
        row.as_object_mut().ok_or_else(invalid)?.remove("id");
        row["session_id"] = json!(id);
        row["runtime_id"] = runtime.clone();
        row["model_json"] = json!(models.get(id).map(Value::to_string));
        row["project_id"] = rows
            .get(&format!("projects:session:{id}"))
            .cloned()
            .unwrap_or_default();
        row["deleted"] = json!(false);
        row["last_seq"] = json!(sequence(host, state, &cursors, &sessions, id).await?);
        rows.insert(format!("thread:{id}"), row);
    }
    Ok(ThreadLookup {
        runtime_threads,
        sessions,
        cursors,
    })
}

pub(super) fn deletion(id: &str) -> Value {
    json!({"session_id":id,"title":"","title_source":"seed","kind":"thread","runtime_id":RUNTIME_ID,
        "deleted":true,"archived":false,"last_seq":0,"created_at_ms":0,"updated_at_ms":release::now_ms()})
}

async fn remove(host: &impl Host, id: &str) -> Result<(), HostError> {
    if host
        .call(services::SESSION, "delete_session", json!({"id":id}))
        .await
        .is_err()
    {
        write(host, "sessions", id, &Value::Null).await?;
    }
    for ns in [
        nacho_contracts::session::SESSION_EVENT_SYNC_NAMESPACE,
        "runtime_threads",
        "thread_model",
        "project_sessions",
    ] {
        write(host, ns, id, &Value::Null).await?;
    }
    crate::decisions::on_session_deleted(host, id).await;
    Ok(())
}

fn merge(row: &mut Value, local: &Value, dirty: bool) {
    let newer = dirty && local["updated_at_ms"].as_u64() > row["updated_at_ms"].as_u64();
    if newer {
        let title = row["title"].clone();
        let source = row["title_source"].clone();
        let keep = rank(row) > rank(local);
        *row = local.clone();
        if keep {
            row["title"] = title;
            row["title_source"] = source;
        }
    } else if rank(local) > rank(row) {
        row["title"] = local["title"].clone();
        row["title_source"] = local["title_source"].clone();
    }
}

async fn record_remote_head(
    host: &impl Host,
    state: &mut Baseline,
    lookup: &ThreadLookup,
    id: &str,
    head: (u64, u64),
) -> Result<(), HostError> {
    let (updated, last) = head;
    if last > lookup.cursor(&state.source, id).unwrap_or_default() {
        state.replay.insert(id.to_owned(), (updated, last));
    }
    if last > 0 {
        window::update(host, id, Some(last), None, None).await?;
    }
    Ok(())
}

pub(super) async fn apply(
    host: &impl Host,
    state: &mut Baseline,
    mut row: Value,
    local: &Rows,
    lookup: &ThreadLookup,
) -> Result<(), HostError> {
    let id = field(&row, "session_id")?.to_owned();
    if row["runtime_id"] != RUNTIME_ID
        || id.contains(['/', '?', '#'])
        || matches!(id.as_str(), "." | "..")
    {
        return Err(invalid());
    }
    let key = format!("thread:{id}");
    if !local.contains_key(&key) && lookup.conflicts(&id) {
        return Ok(());
    }
    let last = row["last_seq"].as_u64().ok_or_else(invalid)?;
    let updated = row["updated_at_ms"].as_u64().ok_or_else(invalid)?;
    let remote_hash = hash(&key, &row);
    let remote_project = row["project_id"].clone();
    if let Some(old) = local.get(&key) {
        let dirty = state.hashes.get(&key) != Some(&hash(&key, old));
        if dirty && state.hashes.get(&key) == Some(&remote_hash) {
            return record_remote_head(host, state, lookup, &id, (updated, last)).await;
        }
        merge(&mut row, old, dirty);
        if !state.hydrated && row["deleted"] == false {
            for name in ["model_json", "project_id"] {
                if row[name].is_null() {
                    row[name] = old[name].clone();
                }
            }
        }
    } else if state.hashes.get(&key) == Some(&remote_hash)
        && state.hydrated
        && row["deleted"] == false
    {
        return Ok(());
    }
    if row["deleted"] == true {
        remove(host, &id).await?;
        state.replay.remove(&id);
        state.hashes.remove(&key);
        state.hashes.remove(&format!("projects:session:{id}"));
        return Ok(());
    }
    row["id"] = json!(id);
    let meta = decode::<SessionMeta>(row.clone())?;
    store::put(host, "sessions", &id, &meta).await?;
    record_remote_head(host, state, lookup, &id, (updated, last)).await?;
    store::put(host, "runtime_threads", &id, &RUNTIME_ID).await?;
    let model = parse(&row["model_json"])?;
    write(host, "thread_model", &id, &model).await?;
    let project = projects::local(state, &row["project_id"]);
    write(host, "project_sessions", &id, &project).await?;
    state.track(&format!("projects:session:{id}"), &remote_project);
    state.hashes.insert(key, remote_hash);
    Ok(())
}


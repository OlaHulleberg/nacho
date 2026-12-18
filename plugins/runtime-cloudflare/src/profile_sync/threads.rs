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
    for ns in ["runtime_threads", "thread_model", "project_sessions"] {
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
            return Ok(());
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
    if last > lookup.cursor(&state.source, &id).unwrap_or_default() {
        state.replay.insert(id.clone(), (updated, last));
    }
    row["id"] = json!(id);
    let meta = decode::<SessionMeta>(row.clone())?;
    store::put(host, "sessions", &id, &meta).await?;
    store::put(host, "runtime_threads", &id, &RUNTIME_ID).await?;
    let model = parse(&row["model_json"])?;
    write(host, "thread_model", &id, &model).await?;
    let project = projects::local(state, &row["project_id"]);
    write(host, "project_sessions", &id, &project).await?;
    state.track(&format!("projects:session:{id}"), &remote_project);
    state.hashes.insert(key, remote_hash);
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::future::Future;

    use nacho_contracts::services;
    use nacho_contracts::storage::KvListReq;

    use super::*;
    use crate::host::{Host, HostError, HostFuture};

    struct CursorHost {
        namespaces: BTreeMap<String, BTreeMap<String, Value>>,
    }

    impl Host for CursorHost {
        fn call<'a>(
            &'a self,
            service: &'a str,
            method: &'a str,
            input: Value,
        ) -> HostFuture<'a, Result<Value, HostError>> {
            let result: Result<Value, HostError> = match (service, method) {
                (services::STORAGE, "kv_list") => {
                    match serde_json::from_value::<KvListReq>(input) {
                        Ok(req) => {
                            let entries: Vec<Value> = self
                                .namespaces
                                .get(&req.namespace)
                                .into_iter()
                                .flatten()
                                .filter(|(key, _)| key.starts_with(&req.prefix))
                                .map(|(key, value)| json!({"key":key,"value":value}))
                                .collect();
                            Ok(json!({"entries":entries}))
                        }
                        Err(error) => Err(HostError::new("decode", error.to_string())),
                    }
                }
                _ => Err(HostError::new("unknown", method)),
            };
            Box::pin(async move { result })
        }

        fn emit<'a>(
            &'a self,
            _topic: &'a str,
            _data: Value,
        ) -> HostFuture<'a, Result<(), HostError>> {
            Box::pin(async { Ok(()) })
        }
    }

    fn block_on<F: Future>(future: F) -> F::Output {
        let mut future = std::pin::pin!(future);
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        loop {
            if let std::task::Poll::Ready(value) = future.as_mut().poll(&mut context) {
                return value;
            }
        }
    }

    #[test]
    fn child_thread_sequence_uses_root_events_url_and_logical_id_cursor() {
        let mut sessions = BTreeMap::new();
        sessions.insert(
            "root".to_owned(),
            json!({"id":"root","title":"Root","kind":"thread","parent_session_id":null}),
        );
        sessions.insert(
            "child".to_owned(),
            json!({"id":"child","title":"Child","kind":"subagent","parent_session_id":"root"}),
        );
        let mut threads = BTreeMap::new();
        threads.insert("child".to_owned(), json!(RUNTIME_ID));
        let base = "https://example.workers.dev";
        let mut cursors = BTreeMap::new();
        cursors.insert(
            json!([format!("{base}/sessions/child/events"), "child"]).to_string(),
            json!(99),
        );
        cursors.insert(
            json!([format!("{base}/sessions/root/events"), "child"]).to_string(),
            json!(7),
        );
        let mut namespaces = BTreeMap::new();
        namespaces.insert("sessions".to_owned(), sessions);
        namespaces.insert("runtime_threads".to_owned(), threads);
        namespaces.insert("remote_event_cursor".to_owned(), cursors);
        let host = CursorHost { namespaces };
        let state = Baseline {
            source: base.to_owned(),
            hydrated: true,
            ..Baseline::default()
        };
        let mut rows = Rows::new();
        block_on(snapshot_with_lookup(&host, &state, &mut rows)).unwrap();
        assert_eq!(rows["thread:child"]["last_seq"], 7);
    }
}

use std::collections::BTreeMap;
use std::sync::Mutex;

use nacho_contracts::session::{
    GetEventsRes, GetSessionRes, ListSessionsRes, SessionKind, SessionMeta,
};
use nacho_contracts::storage::{KvComparePutReq, KvEntry, LogEntry};
use serde_json::{Value, json};

use crate::api;
use crate::fault::Fault;
use crate::rt::block_on;
use crate::store::Store;

mod titles;

#[derive(Default)]
struct Fake {
    before_compare: Option<(&'static str, Value)>,
    entries: BTreeMap<(String, String), Value>,
    logs: BTreeMap<String, Vec<Value>>,
    emitted: Vec<(String, Value)>,
    batch_enabled: bool,
    batch_calls: usize,
    reject_compares: usize,
    fail_delete: bool,
}

#[derive(Default)]
struct FakeStore {
    state: Mutex<Fake>,
}

impl FakeStore {
    fn with<R>(&self, action: impl FnOnce(&mut Fake) -> R) -> R {
        action(
            &mut self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        )
    }
}

impl Store for FakeStore {
    async fn kv_get(&self, namespace: &str, key: &str) -> Result<Option<Value>, Fault> {
        let lookup = (namespace.to_owned(), key.to_owned());
        Ok(self.with(|state| state.entries.get(&lookup).cloned()))
    }

    async fn kv_put(&self, namespace: &str, key: &str, value: Value) -> Result<(), Fault> {
        let lookup = (namespace.to_owned(), key.to_owned());
        self.with(|state| state.entries.insert(lookup, value));
        Ok(())
    }

    async fn kv_compare_put(&self, request: KvComparePutReq) -> Result<bool, Fault> {
        if let Some((method, body)) = self.with(|state| state.before_compare.take()) {
            call(self, method, &body);
        }
        let rejected = self.with(|state| {
            if state.reject_compares == 0 {
                return false;
            }
            state.reject_compares -= 1;
            true
        });
        if rejected {
            return Ok(false);
        }
        self.with(|state| {
            let key = (request.write.namespace, request.write.key);
            if state.entries.get(&key) != request.expected.as_ref() {
                return Ok(false);
            }
            state.entries.insert(key, request.write.value);
            Ok(true)
        })
    }

    async fn kv_delete(&self, namespace: &str, key: &str) -> Result<(), Fault> {
        if self.with(|state| state.fail_delete) {
            return Err(Fault::new("storage", "Failed to delete"));
        }
        let lookup = (namespace.to_owned(), key.to_owned());
        self.with(|state| state.entries.remove(&lookup));
        Ok(())
    }

    async fn kv_list(&self, namespace: &str, prefix: &str) -> Result<Vec<KvEntry>, Fault> {
        let entries = self.with(|state| {
            state
                .entries
                .iter()
                .filter(|((space, key), _)| space == namespace && key.starts_with(prefix))
                .map(|((_, key), value)| KvEntry {
                    key: key.clone(),
                    value: value.clone(),
                })
                .collect()
        });
        Ok(entries)
    }

    async fn log_compare_append(
        &self,
        request: nacho_contracts::storage::LogCompareAppendReq,
    ) -> Result<u64, Fault> {
        self.with(|state| {
            let kv = request.checkpoint.write;
            let key = (kv.namespace, kv.key);
            if state.entries.get(&key) != request.checkpoint.expected.as_ref() {
                return Ok(0);
            }
            state.entries.insert(key, kv.value);
            let log = state.logs.entry(request.append.stream).or_default();
            log.push(request.append.data);
            Ok(log.len() as u64)
        })
    }

    async fn log_compare_append_batch(
        &self,
        request: nacho_contracts::storage::LogCompareAppendBatchReq,
    ) -> Result<Vec<u64>, Fault> {
        let enabled = self.with(|state| state.batch_enabled);
        if !enabled {
            return Err(Fault::new("unknown_method", "log_compare_append_batch"));
        }
        self.with(|state| {
            state.batch_calls += 1;
            let kv = request.checkpoint.write;
            let key = (kv.namespace, kv.key);
            if state.entries.get(&key) != request.checkpoint.expected.as_ref() {
                return Ok(Vec::new());
            }
            state.entries.insert(key, kv.value);
            let mut seqs = Vec::with_capacity(request.appends.len());
            for append in request.appends {
                let log = state.logs.entry(append.stream).or_default();
                log.push(append.data);
                seqs.push(log.len() as u64);
            }
            Ok(seqs)
        })
    }

    async fn log_append(&self, stream: &str, data: Value) -> Result<u64, Fault> {
        Ok(self.with(|state| {
            let log = state.logs.entry(stream.to_owned()).or_default();
            log.push(data);
            log.len() as u64
        }))
    }

    async fn log_read(
        &self,
        stream: &str,
        after_seq: u64,
        limit: Option<usize>,
    ) -> Result<Vec<LogEntry>, Fault> {
        let entries = self.with(|state| state.logs.get(stream).cloned().unwrap_or_default());
        Ok(entries
            .into_iter()
            .enumerate()
            .map(|(index, data)| LogEntry {
                seq: index as u64 + 1,
                data,
            })
            .filter(|entry| entry.seq > after_seq)
            .take(limit.unwrap_or(100))
            .collect())
    }

    async fn emit(&self, topic: &str, data: Value) -> Result<(), Fault> {
        self.with(|state| state.emitted.push((topic.to_owned(), data)));
        Ok(())
    }
}

fn call(store: &FakeStore, method: &str, body: &Value) -> Value {
    let bytes = serde_json::to_vec(body).expect("encode request");
    block_on(api::handle(store, method, &bytes)).expect("dispatch succeeds")
}

fn session(id: &str, title: &str) -> Value {
    json!({ "id": id, "title": title })
}

#[test]
fn declares_session_capability() {
    let manifest = crate::manifest();
    assert_eq!(manifest.id, "nacho.session-log");
    assert_eq!(manifest.version, env!("CARGO_PKG_VERSION"));
    assert!(manifest.provides.iter().any(|key| key == "service.session"));
    assert!(manifest.requires.iter().any(|key| key == "service.storage"));
}

#[test]
fn creates_and_lists_sessions_newest_first() {
    let store = FakeStore::default();
    let first: SessionMeta =
        serde_json::from_value(call(&store, "create_session", &session("alpha", "Alpha")))
            .expect("first");
    let second: SessionMeta =
        serde_json::from_value(call(&store, "create_session", &session("zzz", "Zzz")))
            .expect("second");
    let third: SessionMeta =
        serde_json::from_value(call(&store, "create_session", &session("beta", "Beta")))
            .expect("third");
    assert!(first.created_at_ms > 0);
    assert!(second.created_at_ms > first.created_at_ms);
    assert!(third.created_at_ms > second.created_at_ms);
    let listed: ListSessionsRes =
        serde_json::from_value(call(&store, "list_sessions", &Value::Null)).expect("list");
    let ids: Vec<&str> = listed.sessions.iter().map(|meta| meta.id.as_str()).collect();
    assert_eq!(ids, vec!["beta", "zzz", "alpha"]);
}

#[test]
fn append_event_bumps_session_to_top_and_equal_timestamps_break_ties_by_id_desc() {
    let store = FakeStore::default();
    call(&store, "create_session", &session("s-old", "Old"));
    call(&store, "create_session", &session("s-mid", "Mid"));
    call(&store, "create_session", &session("s-new", "New"));
    call(
        &store,
        "append_event",
        &json!({ "session_id": "s-old", "kind": "user", "payload": { "text": "bump" } }),
    );
    let listed: ListSessionsRes =
        serde_json::from_value(call(&store, "list_sessions", &Value::Null)).expect("list");
    let ids: Vec<&str> = listed.sessions.iter().map(|meta| meta.id.as_str()).collect();
    assert_eq!(ids, vec!["s-old", "s-new", "s-mid"]);

    let legacy_store = FakeStore::default();
    for (id, title) in [("id-a", "A"), ("id-c", "C"), ("id-b", "B")] {
        block_on(legacy_store.kv_put(
            "sessions",
            id,
            json!({
                "id": id,
                "title": title,
                "parent_session_id": null,
                "forked_from_seq": null
            }),
        ))
        .expect("seed legacy");
    }
    let legacy: ListSessionsRes =
        serde_json::from_value(call(&legacy_store, "list_sessions", &Value::Null)).expect("list");
    let legacy_ids: Vec<&str> = legacy.sessions.iter().map(|meta| meta.id.as_str()).collect();
    assert_eq!(legacy_ids, vec!["id-c", "id-b", "id-a"]);
}

#[test]
fn appends_emits_and_reads_events() {
    let store = FakeStore::default();
    call(&store, "create_session", &session("s1", "Session"));
    call(
        &store,
        "append_event",
        &json!({ "session_id": "s1", "kind": "user", "payload": { "text": "hi" } }),
    );
    let event = call(
        &store,
        "append_event",
        &json!({ "session_id": "s1", "kind": "assistant", "payload": { "text": "hello" } }),
    );
    assert_eq!(event["seq"], json!(2));
    let response: GetEventsRes = serde_json::from_value(call(
        &store,
        "get_events",
        &json!({ "session_id": "s1", "after_seq": 1 }),
    ))
    .expect("events");
    assert_eq!(response.events.len(), 1);
    assert_eq!(response.events[0].kind, "assistant");
    assert_eq!(store.with(|state| state.emitted.len()), 2);
}

#[test]
fn chat_events_keep_their_original_time_on_emit_and_replay() {
    let store = FakeStore::default();
    call(&store, "create_session", &session("s1", "Session"));
    let append = |kind, payload| {
        call(
            &store,
            "append_event",
            &json!({"session_id":"s1", "kind":kind, "payload":payload}),
        )
    };
    for kind in ["tool_call", "reasoning_summary", "assistant_message", "tool_result"] {
        let event = append(kind, json!({"content":"test"}));
        assert!(event["payload"]["timestamp_ms"].as_u64().unwrap() > 0);
        store.with(|state| assert_eq!(state.emitted.last().unwrap().1, event));
        let history = call(&store, "get_events", &json!({"session_id":"s1"}));
        assert_eq!(history["events"].as_array().unwrap().last(), Some(&event));
    }
    let recorded = json!({"content":"hi", "timestamp_ms":12345});
    assert_eq!(append("user_message", recorded.clone())["payload"], recorded);
    assert_eq!(append("context_updated", json!({}))["payload"], json!({}));
    assert_eq!(append("error", json!("oops"))["payload"], "oops");
}

#[test]
fn get_events_reads_all_pages_when_limit_is_omitted() {
    let store = FakeStore::default();
    call(&store, "create_session", &session("s1", "Session"));
    for index in 0..1_105 {
        block_on(store.log_append("session:s1", json!({"index": index}))).expect("append");
    }
    let response: GetEventsRes = serde_json::from_value(call(
        &store,
        "get_events",
        &json!({"session_id": "s1", "after_seq": 0}),
    ))
    .expect("events");
    assert_eq!(response.events.len(), 1_105);
    assert_eq!(response.events.last().map(|event| event.seq), Some(1_105));
}

#[test]
fn forks_source_events_up_to_sequence() {
    let store = FakeStore::default();
    call(&store, "create_session", &session("source", "Source"));
    for kind in ["a", "b", "c"] {
        call(
            &store,
            "append_event",
            &json!({ "session_id": "source", "kind": kind, "payload": {} }),
        );
    }
    let meta: SessionMeta = serde_json::from_value(call(
        &store,
        "fork_session",
        &json!({
            "source_session_id": "source",
            "new_session_id": "fork",
            "title": "Fork",
            "up_to_seq": 2
        }),
    ))
    .expect("fork");
    assert_eq!(meta.parent_session_id.as_deref(), Some("source"));
    assert_eq!(meta.forked_from_seq, Some(2));
    let response: GetEventsRes = serde_json::from_value(call(
        &store,
        "get_events",
        &json!({ "session_id": "fork" }),
    ))
    .expect("events");
    assert_eq!(response.events.len(), 2);
    assert_eq!(response.events[1].seq, 2);
    assert_eq!(response.events[1].kind, "b");
}

#[test]
fn saves_and_loads_checkpoints() {
    let store = FakeStore::default();
    call(
        &store,
        "save_checkpoint",
        &json!({ "session_id": "s1", "checkpoint": { "step": 3 } }),
    );
    let saved = call(&store, "get_checkpoint", &json!({ "session_id": "s1" }));
    assert_eq!(saved["checkpoint"]["step"], json!(3));
    let missing = call(&store, "get_checkpoint", &json!({ "session_id": "absent" }));
    assert!(missing["checkpoint"].is_null());
}

#[test]
fn deletes_session_and_checkpoint() {
    let store = FakeStore::default();
    call(&store, "create_session", &session("s1", "First"));
    call(&store, "create_session", &session("s2", "Second"));
    call(
        &store,
        "save_checkpoint",
        &json!({ "session_id": "s1", "checkpoint": { "step": 2 } }),
    );
    call(&store, "delete_session", &json!({ "id": "s1" }));
    let listed: ListSessionsRes =
        serde_json::from_value(call(&store, "list_sessions", &Value::Null)).expect("list");
    assert_eq!(listed.sessions.len(), 1);
    assert_eq!(listed.sessions[0].id, "s2");
    let cp = call(&store, "get_checkpoint", &json!({ "session_id": "s1" }));
    assert!(cp["checkpoint"].is_null());
}

#[test]
fn gets_session_meta_and_returns_none_for_missing() {
    let store = FakeStore::default();
    call(&store, "create_session", &session("root", "Root"));
    call(
        &store,
        "create_child_session",
        &json!({ "id": "child", "title": "Child", "parent_session_id": "root" }),
    );
    let root_res: GetSessionRes =
        serde_json::from_value(call(&store, "get_session", &json!({ "id": "root" })))
            .expect("root res");
    let root = root_res.session.expect("root session");
    assert_eq!(root.id, "root");
    assert_eq!(root.title, "Root");
    assert_eq!(root.kind, SessionKind::Thread);
    assert_eq!(root.parent_session_id, None);
    let child_res: GetSessionRes =
        serde_json::from_value(call(&store, "get_session", &json!({ "id": "child" })))
            .expect("child res");
    let child = child_res.session.expect("child session");
    assert_eq!(child.id, "child");
    assert_eq!(child.title, "Child");
    assert_eq!(child.kind, SessionKind::Subagent);
    assert_eq!(child.parent_session_id.as_deref(), Some("root"));
    let missing_res: GetSessionRes =
        serde_json::from_value(call(&store, "get_session", &json!({ "id": "missing" })))
            .expect("missing res");
    assert!(missing_res.session.is_none());
}

#[test]
fn rejects_unknown_methods() {
    let store = FakeStore::default();
    let bytes = serde_json::to_vec(&Value::Null).expect("encode");
    let error = block_on(api::handle(&store, "nope", &bytes)).expect_err("must fail");
    assert_eq!(error.code, "unknown_method");
}

#[test]
fn remote_projection_marks_only_the_notification_as_replayed() {
    let store = FakeStore::default();
    call(&store, "create_session", &session("s", "Seed"));
    let event = json!({"session_id":"s","kind":"user_message","seq":1,"payload":{"content":"hi"}});
    let request = json!({"source":"remote","session_id":"s","event":event});
    assert_eq!(call(&store, "project_remote", &request), 1);
    assert_eq!(call(&store, "project_remote", &request), 1);
    store.with(|state| {
        assert_eq!(state.emitted.len(), 1);
        let (topic, notification) = &state.emitted[0];
        assert_eq!(topic, nacho_contracts::topics::SESSION_EVENT);
        assert_eq!(notification["replayed"], true);
        assert_eq!(notification["payload"], event["payload"]);
    });
    let history = call(
        &store,
        "get_events",
        &json!({"session_id":"s","after_seq":0}),
    );
    assert_eq!(history["events"][0], event);
}

#[test]
fn remote_batch_projection_appends_atomically_and_falls_back_when_unsupported() {
    for batch_enabled in [true, false] {
        let store = FakeStore::default();
        store.with(|state| state.batch_enabled = batch_enabled);
        call(&store, "create_session", &session("s", "Seed"));
        let events = vec![
            json!({"session_id":"s","kind":"user_message","seq":1,"payload":{"content":"a"}}),
            json!({"session_id":"s","kind":"assistant_message","seq":2,"payload":{"content":"b"}}),
        ];
        let req = json!({"source":"remote","session_id":"s","events":events});
        assert_eq!(call(&store, "project_remote_batch", &req), 2);
        assert_eq!(call(&store, "project_remote_batch", &req), 2);
        store.with(|state| {
            assert_eq!(state.emitted.len(), 2);
            assert_eq!(state.batch_calls, usize::from(batch_enabled));
        });
        let history = call(
            &store,
            "get_events",
            &json!({"session_id":"s","after_seq":0}),
        );
        assert_eq!(history["events"].as_array().expect("events").len(), 2);
    }
}

#[test]
fn active_remote_writer_notifies_once_without_persisting_live_state() {
    let store = FakeStore::default();
    call(&store, "create_session", &session("s", "Seed"));
    let event = json!({"session_id":"s","kind":"user_message","seq":1,"payload":{"content":"hi"}});
    let request = json!({"source":"remote","session_id":"s","event":event,"live":true});
    for _ in 0..2 {
        assert_eq!(call(&store, "project_remote", &request), 1);
    }
    store.with(|state| {
        assert_eq!(state.emitted.len(), 1);
        assert_eq!(state.emitted[0].1["replayed"], false);
    });
    assert_eq!(
        call(&store, "get_events", &json!({"session_id":"s"}))["events"][0],
        event
    );
}

#[test]
fn failed_thread_deletion_never_queues_attachment_release() {
    use nacho_contracts::file_store::OUTPUT_CHANGES;
    let store = FakeStore::default();
    call(&store, "create_session", &session("s", "Original"));
    store.with(|state| state.fail_delete = true);
    let response = block_on(api::handle(&store, "delete_session", br#"{"id":"s"}"#));
    assert!(response.is_err());
    assert!(
        block_on(store.kv_list(OUTPUT_CHANGES, ""))
            .expect("jobs")
            .is_empty()
    );
}

#[test]
fn fork_records_only_copied_outputs_and_routes_releases_after_source_removal() {
    use nacho_contracts::file_store::OUTPUT_CHANGES;
    let store = FakeStore::default();
    call(&store, "create_session", &session("parent", "Original"));
    block_on(store.kv_put("runtime_threads", "parent", json!("remote"))).expect("route");
    for id in ["a", "b"] {
        call(
            &store,
            "append_event",
            &json!({"session_id":"parent","kind":"assistant_attachment",
            "payload":{"session_id":"parent","id":id.repeat(64)}}),
        );
    }
    call(
        &store,
        "fork_session",
        &json!({"source_session_id":"parent","new_session_id":"child","up_to_seq":1}),
    );
    call(&store, "delete_session", &json!({"id":"parent"}));
    block_on(store.kv_delete("runtime_threads", "parent")).expect("unbind");
    call(&store, "delete_session", &json!({"id":"child"}));
    let changes = block_on(store.kv_list(&format!("{OUTPUT_CHANGES}:remote"), "")).expect("jobs");
    assert_eq!(changes.len(), 3);
    assert_eq!(changes[0].value["ids"], json!(["a".repeat(64)]));
    assert_eq!(changes[0].value["release"], false);
    assert_eq!(changes[1].value["release"], true);
    assert_eq!(changes[1].value["holder"], "child");
    assert_eq!(changes[2].value["holder"], "parent");
}

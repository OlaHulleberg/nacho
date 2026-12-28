use std::collections::BTreeMap;
use std::sync::Mutex;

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
    legacy_tail: u8,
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

    async fn log_compare_put_batch(
        &self,
        req: &nacho_contracts::storage::LogComparePutBatchReq,
    ) -> Result<nacho_contracts::storage::LogComparePutBatchRes, Fault> {
        if let Some(check) = &req.checkpoint
            && !self.kv_compare_put(check.clone()).await?
        {
            return Ok(Default::default());
        }
        self.with(|state| {
            let log = state.logs.entry(req.stream.clone()).or_default();
            let mut inserted = 0;
            for e in &req.entries {
                log.resize(log.len().max(e.seq as usize), Value::Null);
                let item = &mut log[e.seq as usize - 1];
                if item.is_null() {
                    *item = e.data.clone();
                    inserted += 1;
                }
            }
            Ok(nacho_contracts::storage::LogComparePutBatchRes {
                matched: true,
                inserted,
                floor: log
                    .iter()
                    .position(|v| !v.is_null())
                    .map_or(0, |i| i as u64 + 1),
            })
        })
    }

    async fn log_compare_append_batch(
        &self,
        request: &nacho_contracts::storage::LogCompareAppendBatchReq,
    ) -> Result<Vec<u64>, Fault> {
        let enabled = self.with(|state| state.batch_enabled);
        if !enabled {
            return Err(Fault::new("unknown_method", "log_compare_append_batch"));
        }
        self.with(|state| {
            state.batch_calls += 1;
            let kv = &request.checkpoint.write;
            let key = (kv.namespace.clone(), kv.key.clone());
            if state.entries.get(&key) != request.checkpoint.expected.as_ref() {
                return Ok(Vec::new());
            }
            state.entries.insert(key, kv.value.clone());
            let mut seqs = Vec::with_capacity(request.appends.len());
            for append in &request.appends {
                let log = state.logs.entry(append.stream.clone()).or_default();
                log.push(append.data.clone());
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
            .take(limit.unwrap_or(100).min(100))
            .collect())
    }

    async fn log_tail(
        &self,
        stream: &str,
        before_seq: Option<u64>,
        limit: usize,
    ) -> Result<Vec<LogEntry>, Fault> {
        let (entries, legacy) = self.with(|state| {
            (
                state.logs.get(stream).cloned().unwrap_or_default(),
                state.legacy_tail,
            )
        });
        let mut filtered: Vec<LogEntry> = entries
            .into_iter()
            .enumerate()
            .map(|(index, data)| LogEntry {
                seq: index as u64 + 1,
                data,
            })
            .filter(|entry| legacy != 0 || before_seq.is_none_or(|upper| entry.seq < upper))
            .collect();
        let start = filtered.len().saturating_sub(limit);
        filtered.drain(..start);
        Ok(filtered)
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
fn project_remote_batch_coalesces_events_and_preserves_delegated_tasks() {
    let store = FakeStore::default();
    store.with(|state| state.batch_enabled = true);
    call(&store, "create_session", &session("s1", "Batch"));
    let batch = json!({
        "source": "https://worker/events",
        "session_id": "s1",
        "events": [
            {"seq": 1, "session_id": "s1", "kind": "tool_result", "payload": {"huge": "x".repeat(4096)}},
            {"seq": 2, "session_id": "s1", "kind": "delegated_task_updated", "payload": {"id": "t1", "status": "done"}},
            {"seq": 3, "session_id": "s1", "kind": "usage_recorded", "payload": {"session_id": "s1", "provider_id": "p", "model": "m", "input_tokens": 1, "output_tokens": 2, "total_tokens": 3, "timestamp_ms": 1}},
            {"seq": 4, "session_id": "s1", "kind": "usage_recorded", "payload": {"session_id": "s1", "provider_id": "p", "model": "m", "input_tokens": 4, "output_tokens": 5, "total_tokens": 9, "timestamp_ms": 2}},
            {"seq": 5, "session_id": "s1", "kind": "assistant_message", "payload": {"content": "hi"}}
        ]
    });
    assert_eq!(call(&store, "project_remote_batch", &batch), json!(5));
    let emitted = store.with(|state| state.emitted.clone());
    let session_events: Vec<_> = emitted
        .iter()
        .filter(|(topic, _)| topic == nacho_contracts::topics::SESSION_EVENT)
        .collect();
    let usage_events: Vec<_> = emitted
        .iter()
        .filter(|(topic, _)| topic == nacho_contracts::topics::USAGE_UPDATED)
        .collect();
    assert_eq!(usage_events.len(), 1);
    assert_eq!(session_events.len(), 2);
    assert_eq!(session_events[0].1["kind"], "delegated_task_updated");
    assert_eq!(session_events[0].1["payload"]["id"], "t1");
    assert_eq!(session_events[0].1["replayed"], true);
    assert_eq!(session_events[1].1["kind"], "assistant_message");
    assert!(session_events[1].1["payload"].is_null());
    assert_eq!(session_events[1].1["replayed"], true);
    let stored = call(&store, "get_events", &json!({"session_id": "s1", "after_seq": 0}));
    assert_eq!(stored["events"].as_array().unwrap().len(), 3);
    assert_eq!(stored["events"][0]["payload"]["huge"].as_str().unwrap().len(), 4096);
}

#[test]
fn project_remote_batch_falls_back_sequentially_when_batch_storage_is_missing() {
    let store = FakeStore::default();
    call(&store, "create_session", &session("s2", "Fallback"));
    let batch = json!({
        "source": "https://worker/events",
        "session_id": "s2",
        "events": [
            {"seq": 1, "session_id": "s2", "kind": "user_message", "payload": {"content": "hello"}},
            {"seq": 2, "session_id": "s2", "kind": "assistant_message", "payload": {"content": "world"}}
        ]
    });
    assert_eq!(call(&store, "project_remote_batch", &batch), json!(2));
    let stored = call(&store, "get_events", &json!({"session_id": "s2", "after_seq": 0}));
    assert_eq!(stored["events"].as_array().unwrap().len(), 2);
    assert_eq!(stored["events"][0]["payload"]["content"], "hello");
    assert_eq!(stored["events"][1]["payload"]["content"], "world");
}

#[test]
fn unbounded_reads_continue_across_short_storage_pages() {
    let store = FakeStore::default();
    store.with(|s| {
        s.logs.insert("events".into(), vec![Value::Null; 205]);
    });
    let entries = block_on(store.log_read_all("events", 2, None)).unwrap();
    assert!(entries.iter().map(|entry| entry.seq).eq(3..=205));
}

#[test]
fn fork_copies_across_short_storage_pages_and_stops_at_requested_sequence() {
    let store = FakeStore::default();
    store.with(|s| {
        s.logs.insert(
            "session:src".into(),
            vec![json!({"kind":"tool_result"}); 300],
        );
    });
    let fork = call(
        &store,
        "fork_session",
        &json!({
            "source_session_id":"src","new_session_id":"copy","up_to_seq":275
        }),
    );
    assert_eq!(fork["forked_from_seq"], 275);
    assert_eq!(store.with(|s| s.logs["session:copy"].len()), 275);
}

#[test]
fn get_events_before_seq_returns_ascending_tail_window() {
    let store = FakeStore::default();
    call(&store, "create_session", &session("s3", "Tail"));
    for i in 1..=10 {
        call(
            &store,
            "append_event",
            &json!({"session_id": "s3", "kind": "user_message", "payload": {"n": i}}),
        );
    }
    let tail = call(
        &store,
        "get_events",
        &json!({"session_id": "s3", "before_seq": 8, "limit": 3}),
    );
    let seqs: Vec<u64> = tail["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|ev| ev["seq"].as_u64().unwrap())
        .collect();
    assert_eq!(seqs, [5, 6, 7]);
}

#[test]
fn get_events_before_seq_falls_back_when_storage_ignores_before_seq() {
    let store = FakeStore::default();
    store.with(|state| state.legacy_tail = 1);
    call(&store, "create_session", &session("s4", "LegacyTail"));
    for i in 1..=20 {
        call(
            &store,
            "append_event",
            &json!({"session_id": "s4", "kind": "user_message", "payload": {"n": i}}),
        );
    }
    let page = call(
        &store,
        "get_events",
        &json!({"session_id": "s4", "before_seq": 15, "limit": 5}),
    );
    let seqs: Vec<u64> = page["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|ev| ev["seq"].as_u64().unwrap())
        .collect();
    assert_eq!(seqs, [10, 11, 12, 13, 14]);
}

#[test]
fn sparse_proxy_frames_are_committed_once_during_reattachment() {
    let store = FakeStore::default();
    block_on(store.kv_put("sessions", "s", session("s", "Chats"))).expect("meta");
    for seq in [2, 5, 2, 5, 9] {
        call(
            &store,
            "append_event",
            &json!({"session_id":"s","kind":"agent_activity","payload":{
                "seq":seq,"operation_id":"op","event_kind":"agent_activity","kind":"plan"
            }}),
        );
    }
    let result = call(
        &store,
        "get_events",
        &json!({"session_id":"s","after_seq":0}),
    );
    assert_eq!(result["events"].as_array().expect("events").len(), 3);
}

#[test]
fn tail_before_and_forward_share_one_ordered_stream() {
    let store = FakeStore::default();
    store.with(|s| s.batch_enabled = true);
    call(&store, "create_session", &session("window", "Window"));
    let req = |start, end| {
        json!({"session_id":"window","source":"test","before_seq":3,"expected_head":4,
 "events":(start..=end).map(|seq|json!({"seq":seq,"session_id":"window","kind":"user_message","payload":seq})).collect::<Vec<_>>()})
    };
    let stale = serde_json::to_vec(&req(1, 2)).expect("encode");
    assert!(block_on(api::handle(&store, "project_remote_tail", &stale)).is_err());
    assert_eq!(
        call(&store, "project_remote_tail", &req(3, 4)),
        json!({"seeded":true,"cursor":4,"floor":3})
    );
    assert_eq!(
        call(&store, "project_remote_before", &req(1, 2))["inserted"],
        2
    );
    assert_eq!(
        call(&store, "project_remote_before", &req(1, 2))["inserted"],
        0
    );
    assert_eq!(call(&store, "project_remote_batch", &req(5, 6)), 6);
    let events = call(&store, "get_events", &json!({"session_id":"window"}));
    assert_eq!(events["events"][5]["payload"], 6);
}

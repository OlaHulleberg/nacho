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

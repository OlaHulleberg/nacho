use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use nacho_contracts::agent::{LoopCheckpoint, LoopPhase};
use nacho_contracts::llm::ModelConfig;
use nacho_contracts::services;
use nacho_contracts::storage::{
    KvBatchOp, KvBatchReq, KvBatchRes, KvConflict, KvGetReq, KvGetRes,
};
use serde_json::{Value, json};

use crate::host::{Host, HostError, HostFuture, decode, encode};
use crate::store;

#[derive(Default)]
struct StatusHost {
    storage: Mutex<BTreeMap<(String, String), (Value, u64)>>,
    inject_cancel_on_first_batch: AtomicBool,
}

impl StatusHost {
    fn handle(&self, service: &str, method: &str, input: Value) -> Result<Value, HostError> {
        match (service, method) {
            (services::STORAGE, "kv_get") => self.kv_get(input),
            (services::STORAGE, "kv_batch") => self.kv_batch(input),
            (services::STORAGE, "kv_delete") => Ok(Value::Null),
            _ => Err(HostError::new("unknown", "unknown method")),
        }
    }

    fn kv_get(&self, input: Value) -> Result<Value, HostError> {
        let req: KvGetReq = decode(input)?;
        let entry = self
            .storage
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&(req.namespace, req.key))
            .cloned();
        let (value, version) = match entry {
            Some((val, ver)) => (Some(val), ver),
            None => (None, 0),
        };
        encode(&KvGetRes { value, version })
    }

    fn kv_batch(&self, input: Value) -> Result<Value, HostError> {
        let req: KvBatchReq = decode(input)?;
        let mut guard = self
            .storage
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if self.inject_cancel_on_first_batch.swap(false, Ordering::SeqCst) {
            let key = ("loop_status".to_owned(), "s1".to_owned());
            let next = guard.get(&key).map_or(1, |(_, v)| v + 1);
            guard.insert(
                key,
                (
                    json!({"running": true, "cancel": true, "step": 0, "detail": "cancel requested"}),
                    next,
                ),
            );
        }
        let conflicts = conflicts(&guard, &req.ops);
        if !conflicts.is_empty() {
            return encode(&KvBatchRes {
                applied: false,
                versions: Vec::new(),
                conflicts,
            });
        }
        let versions = apply(&mut guard, req.ops);
        encode(&KvBatchRes {
            applied: true,
            versions,
            conflicts: Vec::new(),
        })
    }
}

fn conflicts(
    store: &BTreeMap<(String, String), (Value, u64)>,
    ops: &[KvBatchOp],
) -> Vec<KvConflict> {
    let mut out = Vec::new();
    for op in ops {
        let (ns, key, expected) = match op {
            KvBatchOp::Put { namespace, key, expected_version, .. }
            | KvBatchOp::Delete { namespace, key, expected_version } => (namespace, key, expected_version),
        };
        if let Some(exp) = expected {
            let actual = store.get(&(ns.clone(), key.clone())).map_or(0, |(_, v)| *v);
            if actual != *exp {
                out.push(KvConflict {
                    namespace: ns.clone(),
                    key: key.clone(),
                    expected_version: *exp,
                    actual_version: actual,
                });
            }
        }
    }
    out
}

fn apply(store: &mut BTreeMap<(String, String), (Value, u64)>, ops: Vec<KvBatchOp>) -> Vec<u64> {
    let mut versions = Vec::with_capacity(ops.len());
    for op in ops {
        match op {
            KvBatchOp::Put { namespace, key, value, .. } => {
                let k = (namespace, key);
                let next = store.get(&k).map_or(1, |(_, v)| v + 1);
                store.insert(k, (value, next));
                versions.push(next);
            }
            KvBatchOp::Delete { namespace, key, .. } => {
                store.remove(&(namespace, key));
                versions.push(0);
            }
        }
    }
    versions
}

impl Host for StatusHost {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        let result = self.handle(service, method, input);
        Box::pin(async move { result })
    }

    fn emit<'a>(&'a self, _topic: &'a str, _data: Value) -> HostFuture<'a, Result<(), HostError>> {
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
fn touch_cas_retry_preserves_concurrent_cancel() {
    let host = StatusHost::default();
    block_on(store::start_turn(&host, "s1"));
    host.inject_cancel_on_first_batch.store(true, Ordering::SeqCst);
    let cp = LoopCheckpoint {
        session_id: "s1".to_owned(),
        turn_id: 1,
        step: 2,
        max_steps: 4,
        phase: LoopPhase::PendingModel,
        messages: Vec::new(),
        model_config: ModelConfig {
            provider: "mock".to_owned(),
            model: "mock".to_owned(),
            base_url: None,
            api_key: None,
            max_tokens: None,
            reasoning_effort: None,
        },
    };
    block_on(store::touch(&host, &cp));
    assert!(block_on(store::is_cancelled(&host, "s1")));
    let st = block_on(store::status(&host, "s1")).unwrap();
    assert_eq!((st.running, st.step), (true, 2));
}

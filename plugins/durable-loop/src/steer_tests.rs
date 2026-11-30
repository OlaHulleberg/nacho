use std::collections::{BTreeMap, VecDeque};
use std::future::Future;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use nacho_contracts::agent::{LoopCheckpoint, LoopPhase, ResumeReq, RunTurnReq, SteerItem, SteerRes};
use nacho_contracts::exec::CodeModeRunRes;
use nacho_contracts::llm::{CompleteReq, CompleteRes, ModelConfig, ToolCall};
use nacho_contracts::services;
use nacho_contracts::session::{
    AppendEventReq, CheckpointGetReq, CheckpointGetRes, CheckpointSaveReq,
};
use nacho_contracts::storage::{
    KvBatchOp, KvBatchReq, KvBatchRes, KvConflict, KvGetReq, KvGetRes, KvPutReq,
};
use serde_json::{Value, json};

use crate::api;
use crate::driver;
use crate::host::{Host, HostError, HostFuture, decode, encode};
use crate::inbox;
use crate::store;

#[derive(Default)]
struct SteerHost {
    checkpoint: Mutex<Option<LoopCheckpoint>>,
    events: Mutex<Vec<String>>,
    completions: Mutex<VecDeque<CompleteRes>>,
    requests: Mutex<Vec<CompleteReq>>,
    execs: Mutex<VecDeque<CodeModeRunRes>>,
    storage: Mutex<BTreeMap<(String, String), (Value, u64)>>,
    inject_on_save: AtomicBool,
}

impl SteerHost {
    fn scripted() -> Self {
        let host = Self::default();
        let call = ToolCall {
            id: "call-1".to_owned(),
            name: "code_exec".to_owned(),
            arguments: r#"{"code":"x"}"#.to_owned(),
        };
        let mut completions = host
            .completions
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        completions.push_back(CompleteRes {
            content: String::new(),
            tool_calls: vec![call],
            finish_reason: "tool_calls".to_owned(),
            usage: None,
        });
        completions.push_back(CompleteRes {
            content: "finished".to_owned(),
            tool_calls: Vec::new(),
            finish_reason: "stop".to_owned(),
            usage: None,
        });
        drop(completions);
        host.execs
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push_back(CodeModeRunRes {
                stdout: "ok".to_owned(),
                stderr: String::new(),
                exit_code: 0,
                files_modified: Vec::new(),
                files_deleted: Vec::new(),
                backend_used: "isolate".to_owned(),
            });
        host
    }

    fn handle(&self, service: &str, method: &str, input: Value) -> Result<Value, HostError> {
        match (service, method) {
            (services::SESSION, "get_checkpoint") => self.get_checkpoint(input),
            (services::SESSION, "save_checkpoint") => self.save_checkpoint(input),
            (services::SESSION, "append_event") => self.append_event(input),
            (services::LLM, "complete") => self.complete(input),
            (services::CODEMODE, "run") => self.run_code(),
            (services::STORAGE, "kv_get") => self.kv_get(input),
            (services::STORAGE, "kv_put") => self.kv_put(input),
            (services::STORAGE, "kv_batch") => self.kv_batch(input),
            (services::STORAGE, "kv_delete") => Ok(Value::Null),
            _ => Err(HostError::new("unknown", "unknown method")),
        }
    }

    fn get_checkpoint(&self, input: Value) -> Result<Value, HostError> {
        let _req: CheckpointGetReq = decode(input)?;
        let checkpoint = self
            .checkpoint
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
            .and_then(|cp| serde_json::to_value(cp).ok());
        encode(&CheckpointGetRes { checkpoint })
    }

    fn save_checkpoint(&self, input: Value) -> Result<Value, HostError> {
        let req: CheckpointSaveReq = decode(input)?;
        let state: LoopCheckpoint = serde_json::from_value(req.checkpoint)
            .map_err(|error| HostError::new("decode", error.to_string()))?;
        *self
            .checkpoint
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(state);
        if self.inject_on_save.swap(false, Ordering::SeqCst) {
            let mut guard = self
                .storage
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let key = ("loop_inbox".to_owned(), "session".to_owned());
            let (mut items, ver) = match guard.get(&key) {
                Some((val, v)) => (
                    serde_json::from_value::<Vec<SteerItem>>(val.clone()).unwrap_or_default(),
                    *v,
                ),
                None => (Vec::new(), 0),
            };
            items.push(SteerItem {
                prompt: "concurrent steer".to_owned(),
                images: Vec::new(),
            });
            if let Ok(val) = serde_json::to_value(&items) {
                guard.insert(key, (val, ver + 1));
            }
        }
        Ok(Value::Null)
    }

    fn append_event(&self, input: Value) -> Result<Value, HostError> {
        let req: AppendEventReq = decode(input)?;
        self.events
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(req.kind);
        Ok(Value::Null)
    }

    fn complete(&self, input: Value) -> Result<Value, HostError> {
        let req: CompleteReq = decode(input)?;
        self.requests
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(req);
        let res = self
            .completions
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .pop_front()
            .ok_or_else(|| HostError::new("no_completion", "none"))?;
        encode(&res)
    }

    fn run_code(&self) -> Result<Value, HostError> {
        let res = self
            .execs
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .pop_front()
            .ok_or_else(|| HostError::new("no_exec", "none"))?;
        encode(&res)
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

    fn kv_put(&self, input: Value) -> Result<Value, HostError> {
        let req: KvPutReq = decode(input)?;
        let mut guard = self
            .storage
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let key = (req.namespace, req.key);
        let next = guard.get(&key).map_or(1, |(_, v)| v + 1);
        guard.insert(key, (req.value, next));
        Ok(Value::Null)
    }

    fn kv_batch(&self, input: Value) -> Result<Value, HostError> {
        let req: KvBatchReq = decode(input)?;
        let mut guard = self
            .storage
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let conflicts = batch_conflicts(&guard, &req.ops);
        if !conflicts.is_empty() {
            return encode(&KvBatchRes {
                applied: false,
                versions: Vec::new(),
                conflicts,
            });
        }
        let versions = apply_batch(&mut guard, req.ops);
        encode(&KvBatchRes {
            applied: true,
            versions,
            conflicts: Vec::new(),
        })
    }
}

fn batch_conflicts(
    store: &BTreeMap<(String, String), (Value, u64)>,
    ops: &[KvBatchOp],
) -> Vec<KvConflict> {
    let mut conflicts = Vec::new();
    for op in ops {
        let (ns, key, expected) = match op {
            KvBatchOp::Put { namespace, key, expected_version, .. }
            | KvBatchOp::Delete { namespace, key, expected_version } => (namespace, key, expected_version),
        };
        if let Some(exp) = expected {
            let actual = store.get(&(ns.clone(), key.clone())).map_or(0, |(_, v)| *v);
            if actual != *exp {
                conflicts.push(KvConflict {
                    namespace: ns.clone(),
                    key: key.clone(),
                    expected_version: *exp,
                    actual_version: actual,
                });
            }
        }
    }
    conflicts
}

fn apply_batch(
    store: &mut BTreeMap<(String, String), (Value, u64)>,
    ops: Vec<KvBatchOp>,
) -> Vec<u64> {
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

impl Host for SteerHost {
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

fn turn_req(step_budget: Option<u32>) -> RunTurnReq {
    RunTurnReq {
        session_id: "session".to_owned(),
        prompt: "hello".to_owned(),
        images: Vec::new(),
        model_config: ModelConfig {
            provider: "mock".to_owned(),
            model: "mock".to_owned(),
            base_url: None,
            api_key: None,
            max_tokens: None,
            reasoning_effort: None,
        },
        max_steps: 6,
        step_budget,
    }
}

fn dispatch_steer(host: &SteerHost, prompt: &str) -> SteerRes {
    let payload = json!({"session_id": "session", "prompt": prompt});
    let Ok(output) = block_on(api::dispatch(host, services::LOOP, "steer", payload)) else {
        return SteerRes { queued: 0 };
    };
    decode(output).unwrap_or(SteerRes { queued: 0 })
}

#[test]
fn steer_queued_mid_turn_is_drained_before_next_model_step() {
    let host = SteerHost::scripted();
    let _ = block_on(driver::run_turn(&host, turn_req(Some(1)))).unwrap();
    let _ = block_on(driver::resume(
        &host,
        ResumeReq {
            session_id: "session".to_owned(),
            step_budget: Some(1),
        },
    ))
    .unwrap();
    assert_eq!(dispatch_steer(&host, "focus on tests").queued, 1);
    assert_eq!(dispatch_steer(&host, "keep it short").queued, 2);

    let done = block_on(driver::resume(
        &host,
        ResumeReq {
            session_id: "session".to_owned(),
            step_budget: None,
        },
    ))
    .unwrap();
    assert_eq!(
        done.phase,
        LoopPhase::Completed {
            answer: "finished".to_owned()
        }
    );
    let requests = host
        .requests
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let second = &requests[1];
    let user_texts: Vec<&str> = second
        .messages
        .iter()
        .filter(|m| m.role == "user")
        .map(|m| m.content.as_str())
        .collect();
    assert_eq!(user_texts, vec!["hello", "focus on tests", "keep it short"]);
    assert!(block_on(inbox::peek(&host, "session")).unwrap().is_empty());
}

#[test]
fn unconsumed_steer_remains_queued_after_completion_and_cancel() {
    let host = SteerHost::default();
    host.completions
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .push_back(CompleteRes {
            content: "done".to_owned(),
            tool_calls: Vec::new(),
            finish_reason: "stop".to_owned(),
            usage: None,
        });
    let _ = block_on(driver::run_turn(&host, turn_req(None))).unwrap();
    assert_eq!(dispatch_steer(&host, "after done").queued, 1);
    let remaining = block_on(inbox::peek(&host, "session")).unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].prompt, "after done");

    let host2 = SteerHost::scripted();
    let _ = block_on(driver::run_turn(&host2, turn_req(Some(1)))).unwrap();
    assert_eq!(dispatch_steer(&host2, "queued before cancel").queued, 1);
    block_on(store::cancel(&host2, "session")).unwrap();
    let _ = block_on(driver::resume(
        &host2,
        ResumeReq {
            session_id: "session".to_owned(),
            step_budget: None,
        },
    ))
    .unwrap();
    let kept = block_on(inbox::peek(&host2, "session")).unwrap();
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].prompt, "queued before cancel");
}

#[test]
fn cas_conflict_during_drain_retains_newly_arrived_steer() {
    let host = SteerHost::scripted();
    let _ = block_on(driver::run_turn(&host, turn_req(Some(1)))).unwrap();
    let _ = block_on(driver::resume(
        &host,
        ResumeReq {
            session_id: "session".to_owned(),
            step_budget: Some(1),
        },
    ))
    .unwrap();
    assert_eq!(dispatch_steer(&host, "first steer").queued, 1);
    host.inject_on_save.store(true, Ordering::SeqCst);

    let done = block_on(driver::resume(
        &host,
        ResumeReq {
            session_id: "session".to_owned(),
            step_budget: None,
        },
    ))
    .unwrap();
    assert_eq!(
        done.phase,
        LoopPhase::Completed {
            answer: "finished".to_owned()
        }
    );
    let remaining = block_on(inbox::peek(&host, "session")).unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].prompt, "concurrent steer");
}

#[test]
fn queued_steer_between_turns_lands_before_next_turn_prompt() {
    let host = SteerHost::default();
    let mut completions = host
        .completions
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    completions.push_back(CompleteRes {
        content: "first reply".to_owned(),
        tool_calls: Vec::new(),
        finish_reason: "stop".to_owned(),
        usage: None,
    });
    completions.push_back(CompleteRes {
        content: "second reply".to_owned(),
        tool_calls: Vec::new(),
        finish_reason: "stop".to_owned(),
        usage: None,
    });
    drop(completions);

    let _ = block_on(driver::run_turn(&host, turn_req(None))).unwrap();
    assert_eq!(dispatch_steer(&host, "older steer").queued, 1);

    let mut second_req = turn_req(None);
    second_req.prompt = "newer prompt".to_owned();
    let _ = block_on(driver::run_turn(&host, second_req)).unwrap();

    let requests = host
        .requests
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let user_texts: Vec<&str> = requests[1]
        .messages
        .iter()
        .filter(|m| m.role == "user")
        .map(|m| m.content.as_str())
        .collect();
    assert_eq!(user_texts, vec!["hello", "older steer", "newer prompt"]);
    assert!(block_on(inbox::peek(&host, "session")).unwrap().is_empty());
}

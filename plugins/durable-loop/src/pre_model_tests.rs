use std::collections::{BTreeMap, VecDeque};
use std::future::Future;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use nacho_contracts::agent::{
    LoopCheckpoint, LoopPhase, PreModelMessage, PreModelPayload, PreModelPhase, RunTurnReq,
};
use nacho_contracts::exec::CodeModeRunRes;
use nacho_contracts::llm::{ChatMessage, CompleteReq, CompleteRes, ModelConfig, ToolCall, ToolDef};
use nacho_contracts::services;
use nacho_contracts::session::{AppendEventReq, CheckpointSaveReq};
use nacho_contracts::storage::{
    KvBatchOp, KvBatchReq, KvBatchRes, KvConflict, KvGetReq, KvGetRes, KvPutReq,
};
use nacho_contracts::topics;
use serde_json::{Value, json};

use crate::driver;
use crate::host::{Host, HostError, HostFuture, decode, encode};
use crate::pre_model;
use crate::store;

type InterceptFn = Box<dyn Fn(&PreModelHost, PreModelPayload) -> PreModelPayload + Send + Sync>;

#[derive(Default)]
struct PreModelHost {
    kv: Mutex<BTreeMap<(String, String), (Value, u64)>>,
    events: Mutex<Vec<(String, Value)>>,
    completions: Mutex<VecDeque<CompleteRes>>,
    requests: Mutex<Vec<CompleteReq>>,
    execs: Mutex<VecDeque<CodeModeRunRes>>,
    interceptor: Option<InterceptFn>,
    fail_next_batch: AtomicUsize,
}

impl PreModelHost {
    fn put_kv_direct(&self, ns: &str, key: &str, val: Value) -> u64 {
        let mut guard = self.kv.lock().unwrap_or_else(|e| e.into_inner());
        let cur = guard
            .get(&(ns.to_owned(), key.to_owned()))
            .map_or(0, |(_, v)| *v);
        guard.insert((ns.to_owned(), key.to_owned()), (val, cur + 1));
        cur + 1
    }

    fn get_kv_direct(&self, ns: &str, key: &str) -> (Option<Value>, u64) {
        self.kv
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&(ns.to_owned(), key.to_owned()))
            .map_or((None, 0), |(v, ver)| (Some(v.clone()), *ver))
    }

    fn handle(&self, service: &str, method: &str, input: Value) -> Result<Value, HostError> {
        match (service, method) {
            (services::STORAGE, "kv_get") => self.kv_get(input),
            (services::STORAGE, "kv_put") => self.kv_put(input),
            (services::STORAGE, "kv_batch") => self.kv_batch(input),
            (services::STORAGE, "kv_delete") => Ok(Value::Null),
            (services::SESSION, "save_checkpoint") => {
                let req: CheckpointSaveReq = decode(input)?;
                let _ = self.put_kv_direct(store::CHECKPOINTS_NS, &req.session_id, req.checkpoint);
                Ok(Value::Null)
            }
            (services::SESSION, "append_event") => {
                let req: AppendEventReq = decode(input)?;
                self.events
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push((req.kind, req.payload));
                Ok(Value::Null)
            }
            (services::LLM, "complete") => self.complete(input),
            (services::CODEMODE, "tool_def") => encode(&ToolDef {
                name: "code_exec".to_owned(),
                description: String::new(),
                parameters: json!({}),
            }),
            (services::CODEMODE, "run") => {
                let res = self
                    .execs
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .pop_front()
                    .ok_or_else(|| HostError::new("no_exec", "no exec queued"))?;
                encode(&res)
            }
            _ => Err(HostError::new("service_not_found", format!("{service}.{method}"))),
        }
    }

    fn kv_get(&self, input: Value) -> Result<Value, HostError> {
        let req: KvGetReq = decode(input)?;
        let (value, version) = self.get_kv_direct(&req.namespace, &req.key);
        encode(&KvGetRes { value, version })
    }

    fn kv_put(&self, input: Value) -> Result<Value, HostError> {
        let req: KvPutReq = decode(input)?;
        let _ = self.put_kv_direct(&req.namespace, &req.key, req.value);
        Ok(Value::Null)
    }

    fn kv_batch(&self, input: Value) -> Result<Value, HostError> {
        if self.fail_next_batch.load(Ordering::SeqCst) > 0 {
            self.fail_next_batch.fetch_sub(1, Ordering::SeqCst);
            return encode(&KvBatchRes {
                applied: false,
                versions: Vec::new(),
                conflicts: vec![KvConflict {
                    namespace: store::CHECKPOINTS_NS.to_owned(),
                    key: "s1".to_owned(),
                    expected_version: 1,
                    actual_version: 2,
                }],
            });
        }
        let req: KvBatchReq = decode(input)?;
        let mut guard = self.kv.lock().unwrap_or_else(|e| e.into_inner());
        let mut next = guard.clone();
        let mut versions = Vec::with_capacity(req.ops.len());
        let mut conflicts = Vec::new();
        for op in req.ops {
            apply_op(&mut next, op, &mut versions, &mut conflicts);
        }
        if !conflicts.is_empty() {
            return encode(&KvBatchRes {
                applied: false,
                versions: Vec::new(),
                conflicts,
            });
        }
        *guard = next;
        encode(&KvBatchRes {
            applied: true,
            versions,
            conflicts: Vec::new(),
        })
    }

    fn complete(&self, input: Value) -> Result<Value, HostError> {
        let req: CompleteReq = decode(input)?;
        self.requests
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(req);
        let res = self
            .completions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop_front()
            .ok_or_else(|| HostError::new("no_completion", "no completion queued"))?;
        encode(&res)
    }
}

fn apply_op(
    store: &mut BTreeMap<(String, String), (Value, u64)>,
    op: KvBatchOp,
    versions: &mut Vec<u64>,
    conflicts: &mut Vec<KvConflict>,
) {
    let (ns, key, expected, value) = match op {
        KvBatchOp::Put {
            namespace,
            key,
            value,
            expected_version,
        } => (namespace, key, expected_version, Some(value)),
        KvBatchOp::Delete {
            namespace,
            key,
            expected_version,
        } => (namespace, key, expected_version, None),
    };
    let cur = store.get(&(ns.clone(), key.clone())).map_or(0, |(_, v)| *v);
    if let Some(exp) = expected
        && exp != cur
    {
        conflicts.push(KvConflict {
            namespace: ns,
            key,
            expected_version: exp,
            actual_version: cur,
        });
        return;
    }
    match value {
        Some(v) => {
            store.insert((ns, key), (v, cur + 1));
            versions.push(cur + 1);
        }
        None => {
            store.remove(&(ns, key));
            versions.push(0);
        }
    }
}

impl Host for PreModelHost {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        let res = self.handle(service, method, input);
        Box::pin(async move { res })
    }

    fn emit<'a>(&'a self, _topic: &'a str, _data: Value) -> HostFuture<'a, Result<(), HostError>> {
        Box::pin(async { Ok(()) })
    }

    fn emit_intercept<'a>(
        &'a self,
        topic: &'a str,
        data: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        let out = if topic == topics::AGENT_PRE_MODEL
            && let Some(hook) = &self.interceptor
            && let Ok(payload) = decode::<PreModelPayload>(data.clone())
        {
            encode(&hook(self, payload))
        } else {
            Ok(data)
        };
        Box::pin(async move { out })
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

fn mock_config() -> ModelConfig {
    ModelConfig {
        provider: "mock".to_owned(),
        model: "mock-model".to_owned(),
        base_url: None,
        api_key: None,
        max_tokens: None,
        reasoning_effort: None,
    }
}

fn seeded_checkpoint(session_id: &str) -> LoopCheckpoint {
    LoopCheckpoint {
        session_id: session_id.to_owned(),
        turn_id: 1,
        step: 0,
        max_steps: 6,
        phase: LoopPhase::PendingModel,
        messages: vec![ChatMessage {
            role: "system".to_owned(),
            content: "immutable system prompt".to_owned(),
            images: Vec::new(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        }],
        model_config: mock_config(),
    }
}

fn push_two_step_script(host: &PreModelHost) {
    let mut completions = host.completions.lock().unwrap_or_else(|e| e.into_inner());
    completions.push_back(CompleteRes {
        content: String::new(),
        tool_calls: vec![ToolCall {
            id: "c1".to_owned(),
            name: "code_exec".to_owned(),
            arguments: r#"{"code":"echo 1"}"#.to_owned(),
        }],
        finish_reason: "tool_calls".to_owned(),
        usage: None,
    });
    completions.push_back(CompleteRes {
        content: "all done".to_owned(),
        tool_calls: Vec::new(),
        finish_reason: "stop".to_owned(),
        usage: None,
    });
    host.execs
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push_back(CodeModeRunRes {
            stdout: "1".to_owned(),
            stderr: String::new(),
            exit_code: 0,
            files_modified: Vec::new(),
            files_deleted: Vec::new(),
            backend_used: "mock".to_owned(),
        });
}

#[test]
fn two_step_prefix_stays_byte_identical_and_system_prompt_immutable() {
    let host = PreModelHost {
        interceptor: Some(Box::new(|_, mut payload| {
            if payload.phase == PreModelPhase::BeforeStep {
                assert_eq!(
                    payload.head_system_prompt.as_deref(),
                    Some("immutable system prompt")
                );
                payload.append.push(PreModelMessage {
                    content: format!("diff step {}", payload.step),
                    images: Vec::new(),
                    visible: false,
                });
            }
            payload
        })),
        ..PreModelHost::default()
    };
    let cp = seeded_checkpoint("s1");
    let _ = host.put_kv_direct(store::CHECKPOINTS_NS, "s1", encode(&cp).unwrap());
    push_two_step_script(&host);

    let res = block_on(driver::run_turn(
        &host,
        RunTurnReq {
            session_id: "s1".to_owned(),
            prompt: "start".to_owned(),
            images: Vec::new(),
            model_config: mock_config(),
            max_steps: 6,
            step_budget: None,
        },
    ))
    .unwrap();
    assert!(matches!(res.phase, LoopPhase::Completed { .. }));

    let reqs = host.requests.lock().unwrap();
    assert_eq!(reqs.len(), 2);
    let prefix_len = reqs[0].messages.len();
    let step1_bytes = serde_json::to_vec(&reqs[0].messages).unwrap();
    let step2_prefix = serde_json::to_vec(&reqs[1].messages[..prefix_len]).unwrap();
    assert_eq!(step1_bytes, step2_prefix);
    assert_eq!(reqs[1].messages[0].role, "system");
    assert_eq!(reqs[1].messages[0].content, "immutable system prompt");
    assert_eq!(reqs[1].messages.last().unwrap().role, "user");
    assert_eq!(reqs[1].messages.last().unwrap().content, "diff step 2");
}

#[test]
fn atomic_kv_ops_commit_with_checkpoint_and_rerun_on_cas_conflict() {
    let runs = std::sync::Arc::new(AtomicUsize::new(0));
    let runs_hook = std::sync::Arc::clone(&runs);
    let host = PreModelHost {
        interceptor: Some(Box::new(move |h, mut payload| {
            let attempt = runs_hook.fetch_add(1, Ordering::SeqCst) + 1;
            let (_, ver) = h.get_kv_direct("prompt_diff", "s1");
            payload.append.push(PreModelMessage {
                content: format!("ctx attempt {attempt}"),
                images: Vec::new(),
                visible: false,
            });
            payload.append.push(PreModelMessage {
                content: "visible note".to_owned(),
                images: Vec::new(),
                visible: true,
            });
            payload.kv_ops.push(KvBatchOp::Put {
                namespace: "prompt_diff".to_owned(),
                key: "s1".to_owned(),
                value: json!({ "last_attempt": attempt }),
                expected_version: Some(ver),
            });
            payload
        })),
        fail_next_batch: AtomicUsize::new(1),
        ..PreModelHost::default()
    };
    let mut cp = seeded_checkpoint("s1");
    let _ = host.put_kv_direct(store::CHECKPOINTS_NS, "s1", encode(&cp).unwrap());

    let changed =
        block_on(pre_model::drain(&host, &mut cp, PreModelPhase::BeforeStep, None)).unwrap();
    assert!(changed);
    assert_eq!(runs.load(Ordering::SeqCst), 2);
    let (diff_val, _) = host.get_kv_direct("prompt_diff", "s1");
    assert_eq!(diff_val, Some(json!({ "last_attempt": 2 })));
    let events = host.events.lock().unwrap();
    assert_eq!(events[0].0, "context_message");
    assert_eq!(events[0].1["content"], "ctx attempt 2");
    assert_eq!(events[1].0, "user_message");
    assert_eq!(events[1].1["content"], "visible note");
}

#[test]
fn external_kv_ops_reject_all_reserved_namespaces() {
    for reserved in [
        "checkpoints",
        "loop_checkpoints",
        "loop_status",
        "loop_stream",
        "loop_inbox",
    ] {
        let ns = reserved.to_owned();
        let host = PreModelHost {
            interceptor: Some(Box::new(move |_, mut payload| {
                payload.kv_ops.push(KvBatchOp::Delete {
                    namespace: ns.clone(),
                    key: "s1".to_owned(),
                    expected_version: None,
                });
                payload
            })),
            ..PreModelHost::default()
        };
        let mut cp = seeded_checkpoint("s1");
        let _ = host.put_kv_direct(store::CHECKPOINTS_NS, "s1", encode(&cp).unwrap());
        let err = block_on(pre_model::drain(
            &host,
            &mut cp,
            PreModelPhase::BeforeStep,
            None,
        ))
        .unwrap_err();
        assert_eq!(err.code, "forbidden", "expected forbidden for {reserved}");
    }
}

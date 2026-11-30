use std::collections::{BTreeMap, VecDeque};
use std::future::Future;
use std::sync::Mutex;

use nacho_contracts::agent::{
    LoopPhase, PreModelMessage, PreModelPayload, PreModelPhase, RunTurnReq, SteerReq,
};
use nacho_contracts::exec::CodeModeRunRes;
use nacho_contracts::llm::{CompleteReq, CompleteRes, ModelConfig, ToolCall, ToolDef};
use nacho_contracts::services;
use nacho_contracts::session::{AppendEventReq, CheckpointSaveReq};
use nacho_contracts::storage::{
    KvBatchOp, KvBatchReq, KvBatchRes, KvConflict, KvGetReq, KvGetRes, KvPutReq,
};
use nacho_contracts::topics;
use serde_json::{Value, json};

use crate::api;
use crate::driver;
use crate::host::{Host, HostError, HostFuture, decode, encode};
use crate::inbox;
use crate::store;

type OnCompleteFn = Box<dyn Fn(&SteerHost, usize) + Send + Sync>;
type InterceptFn = Box<dyn Fn(PreModelPayload) -> PreModelPayload + Send + Sync>;

#[derive(Default)]
struct SteerHost {
    kv: Mutex<BTreeMap<(String, String), (Value, u64)>>,
    events: Mutex<Vec<(String, Value)>>,
    emitted: Mutex<Vec<(String, Value)>>,
    completions: Mutex<VecDeque<CompleteRes>>,
    requests: Mutex<Vec<CompleteReq>>,
    execs: Mutex<VecDeque<CodeModeRunRes>>,
    on_complete: Option<OnCompleteFn>,
    interceptor: Option<InterceptFn>,
}

impl SteerHost {
    fn put_kv(&self, ns: &str, key: &str, value: Value) {
        let mut guard = self.kv.lock().unwrap_or_else(|e| e.into_inner());
        let cur = guard
            .get(&(ns.to_owned(), key.to_owned()))
            .map_or(0, |(_, v)| *v);
        guard.insert((ns.to_owned(), key.to_owned()), (value, cur + 1));
    }

    fn handle(&self, service: &str, method: &str, input: Value) -> Result<Value, HostError> {
        match (service, method) {
            (services::STORAGE, "kv_get") => self.kv_get(input),
            (services::STORAGE, "kv_put") => {
                let req: KvPutReq = decode(input)?;
                self.put_kv(&req.namespace, &req.key, req.value);
                Ok(Value::Null)
            }
            (services::STORAGE, "kv_delete") => Ok(Value::Null),
            (services::STORAGE, "kv_batch") => self.kv_batch(input),
            (services::SESSION, "save_checkpoint") => {
                let req: CheckpointSaveReq = decode(input)?;
                self.put_kv(store::CHECKPOINTS_NS, &req.session_id, req.checkpoint);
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
        let (value, version) = self
            .kv
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&(req.namespace, req.key))
            .map_or((None, 0), |(v, ver)| (Some(v.clone()), *ver));
        encode(&KvGetRes { value, version })
    }

    fn kv_batch(&self, input: Value) -> Result<Value, HostError> {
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
        let idx = {
            let mut reqs = self.requests.lock().unwrap_or_else(|e| e.into_inner());
            reqs.push(req);
            reqs.len() - 1
        };
        if let Some(hook) = &self.on_complete {
            hook(self, idx);
        }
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

impl Host for SteerHost {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        let res = self.handle(service, method, input);
        Box::pin(async move { res })
    }

    fn emit<'a>(&'a self, topic: &'a str, data: Value) -> HostFuture<'a, Result<(), HostError>> {
        self.emitted
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((topic.to_owned(), data));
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
            encode(&hook(payload))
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

fn mock_req(session_id: &str, prompt: &str, max_steps: u32) -> RunTurnReq {
    RunTurnReq {
        session_id: session_id.to_owned(),
        prompt: prompt.to_owned(),
        images: Vec::new(),
        model_config: ModelConfig {
            provider: "mock".to_owned(),
            model: "mock-model".to_owned(),
            base_url: None,
            api_key: None,
            max_tokens: None,
            reasoning_effort: None,
        },
        max_steps,
        step_budget: None,
    }
}

fn queue_steer(host: &SteerHost, session_id: &str, prompt: &str) {
    let req = SteerReq {
        session_id: session_id.to_owned(),
        prompt: prompt.to_owned(),
        images: Vec::new(),
    };
    if let Ok(encoded) = encode(&req) {
        let _ = block_on(api::dispatch(host, services::LOOP, "steer", encoded));
    }
}

#[test]
fn mid_turn_steer_drains_after_external_context_diff() {
    let host = SteerHost {
        on_complete: Some(Box::new(|h, idx| {
            if idx == 0 {
                queue_steer(h, "s1", "mid-turn steer");
            }
        })),
        interceptor: Some(Box::new(|mut payload| {
            if payload.phase == PreModelPhase::BeforeStep && payload.step == 2 {
                payload.append.push(PreModelMessage {
                    content: "context diff".to_owned(),
                    images: Vec::new(),
                    visible: false,
                });
            }
            payload
        })),
        ..SteerHost::default()
    };
    host.completions.lock().unwrap().push_back(CompleteRes {
        content: String::new(),
        tool_calls: vec![ToolCall {
            id: "c1".to_owned(),
            name: "code_exec".to_owned(),
            arguments: r#"{"code":"echo hi"}"#.to_owned(),
        }],
        finish_reason: "tool_calls".to_owned(),
        usage: None,
    });
    host.completions.lock().unwrap().push_back(CompleteRes {
        content: "handled steer".to_owned(),
        tool_calls: Vec::new(),
        finish_reason: "stop".to_owned(),
        usage: None,
    });
    host.execs.lock().unwrap().push_back(CodeModeRunRes {
        stdout: "hi".to_owned(),
        stderr: String::new(),
        exit_code: 0,
        files_modified: Vec::new(),
        files_deleted: Vec::new(),
        backend_used: "mock".to_owned(),
    });

    let res = block_on(driver::run_turn(&host, mock_req("s1", "first", 6))).unwrap();
    assert_eq!(
        res.phase,
        LoopPhase::Completed {
            answer: "handled steer".to_owned()
        }
    );
    let reqs = host.requests.lock().unwrap();
    let msgs = &reqs[1].messages;
    assert_eq!(msgs[msgs.len() - 2].content, "context diff");
    assert_eq!(msgs[msgs.len() - 1].content, "mid-turn steer");
}

#[test]
fn late_steer_triggers_before_finish_and_skips_early_agent_done() {
    let host = SteerHost {
        on_complete: Some(Box::new(|h, idx| {
            if idx == 0 {
                queue_steer(h, "s1", "late steer");
            }
        })),
        ..SteerHost::default()
    };
    host.completions.lock().unwrap().push_back(CompleteRes {
        content: "first answer".to_owned(),
        tool_calls: Vec::new(),
        finish_reason: "stop".to_owned(),
        usage: None,
    });
    host.completions.lock().unwrap().push_back(CompleteRes {
        content: "final answer".to_owned(),
        tool_calls: Vec::new(),
        finish_reason: "stop".to_owned(),
        usage: None,
    });

    let res = block_on(driver::run_turn(&host, mock_req("s1", "hello", 4))).unwrap();
    assert_eq!(
        res.phase,
        LoopPhase::Completed {
            answer: "final answer".to_owned()
        }
    );
    assert_eq!(host.requests.lock().unwrap().len(), 2);
    let done_events: Vec<Value> = host
        .emitted
        .lock()
        .unwrap()
        .iter()
        .filter(|(t, _)| t == topics::AGENT_DONE)
        .map(|(_, v)| v.clone())
        .collect();
    assert_eq!(done_events.len(), 1);
    assert_eq!(done_events[0]["answer"], "final answer");
}

#[test]
fn before_finish_skipped_at_max_steps_or_cancel_retaining_steer() {
    let host = SteerHost {
        on_complete: Some(Box::new(|h, idx| {
            if idx == 0 {
                queue_steer(h, "s_max", "retain me");
            }
        })),
        ..SteerHost::default()
    };
    host.completions.lock().unwrap().push_back(CompleteRes {
        content: "hit limit".to_owned(),
        tool_calls: Vec::new(),
        finish_reason: "stop".to_owned(),
        usage: None,
    });

    let res = block_on(driver::run_turn(&host, mock_req("s_max", "go", 1))).unwrap();
    assert_eq!(
        res.phase,
        LoopPhase::Completed {
            answer: "hit limit".to_owned()
        }
    );
    let (remaining, _) = block_on(inbox::load_raw(&host, "s_max")).unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].prompt, "retain me");

    let cancel_host = SteerHost {
        on_complete: Some(Box::new(|h, idx| {
            if idx == 0 {
                queue_steer(h, "s_cancel", "retain on cancel");
                let _ = block_on(store::cancel(h, "s_cancel"));
            }
        })),
        ..SteerHost::default()
    };
    cancel_host.completions.lock().unwrap().push_back(CompleteRes {
        content: "stopping".to_owned(),
        tool_calls: Vec::new(),
        finish_reason: "stop".to_owned(),
        usage: None,
    });
    let _ = block_on(driver::run_turn(&cancel_host, mock_req("s_cancel", "go", 4))).unwrap();
    let (kept, _) = block_on(inbox::load_raw(&cancel_host, "s_cancel")).unwrap();
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].prompt, "retain on cancel");
}

#[test]
fn pre_turn_steers_drain_before_new_turn_prompt() {
    let host = SteerHost::default();
    queue_steer(&host, "s_pre", "queued before turn");
    host.completions.lock().unwrap().push_back(CompleteRes {
        content: "saw both".to_owned(),
        tool_calls: Vec::new(),
        finish_reason: "stop".to_owned(),
        usage: None,
    });

    let res = block_on(driver::run_turn(&host, mock_req("s_pre", "new prompt", 4))).unwrap();
    assert_eq!(
        res.phase,
        LoopPhase::Completed {
            answer: "saw both".to_owned()
        }
    );
    let reqs = host.requests.lock().unwrap();
    assert_eq!(reqs[0].messages.len(), 2);
    assert_eq!(reqs[0].messages[0].content, "queued before turn");
    assert_eq!(reqs[0].messages[1].content, "new prompt");
    let user_events: Vec<String> = host
        .events
        .lock()
        .unwrap()
        .iter()
        .filter(|(k, _)| k == "user_message")
        .map(|(_, v)| v["content"].as_str().unwrap_or_default().to_owned())
        .collect();
    assert_eq!(user_events, vec!["queued before turn", "new prompt"]);
}

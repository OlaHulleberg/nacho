#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, VecDeque};
use std::future::Future;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use nacho_contracts::agent::{
    LoopPhase, PreModelPayload, PreModelPhase, RunTurnReq, SystemPromptPayload,
    SystemPromptSection,
};
use nacho_contracts::exec::CodeModeRunRes;
use nacho_contracts::llm::{CompleteRes, ModelConfig, ToolCall, ToolDef};
use nacho_contracts::services;
use nacho_contracts::session::{AppendEventReq, CheckpointSaveReq};
use nacho_contracts::storage::{
    KvBatchOp, KvBatchReq, KvBatchRes, KvGetReq, KvGetRes, KvPutReq,
};
use nacho_contracts::topics;
use serde_json::{Value, json};

use crate::driver;
use crate::host::{Host, HostError, HostFuture, decode, encode};
use crate::store;
use crate::system_prompt;

type SystemPromptHook = Box<dyn Fn(SystemPromptPayload) -> SystemPromptPayload + Send + Sync>;

#[derive(Default)]
struct PromptTestHost {
    kv: Mutex<BTreeMap<(String, String), (Value, u64)>>,
    completions: Mutex<VecDeque<CompleteRes>>,
    execs: Mutex<VecDeque<CodeModeRunRes>>,
    system_prompt_emits: AtomicUsize,
    pre_model_payloads: Mutex<Vec<PreModelPayload>>,
    system_prompt_hook: Option<SystemPromptHook>,
}

impl PromptTestHost {
    fn handle(&self, service: &str, method: &str, input: Value) -> Result<Value, HostError> {
        match (service, method) {
            (services::STORAGE, "kv_get") => self.kv_get(input),
            (services::STORAGE, "kv_put") => self.kv_put(input),
            (services::STORAGE, "kv_batch") => self.kv_batch(input),
            (services::STORAGE, "kv_delete") => Ok(Value::Null),
            (services::SESSION, "save_checkpoint") => {
                let req: CheckpointSaveReq = decode(input)?;
                self.put_kv(store::CHECKPOINTS_NS, &req.session_id, req.checkpoint);
                Ok(Value::Null)
            }
            (services::SESSION, "append_event") => {
                let _req: AppendEventReq = decode(input)?;
                Ok(Value::Null)
            }
            (services::LLM, "complete") => self.complete(),
            (services::CODEMODE, "tool_def") => encode(&named_tool("code_exec")),
            (services::CODEMODE, "run") => self.run_exec(),
            _ => Err(HostError::new(
                "service_not_found",
                format!("{service}.{method}"),
            )),
        }
    }

    fn put_kv(&self, ns: &str, key: &str, val: Value) {
        let mut guard = self.kv.lock().unwrap_or_else(|e| e.into_inner());
        let ver = guard
            .get(&(ns.to_owned(), key.to_owned()))
            .map_or(0, |(_, v)| *v);
        guard.insert((ns.to_owned(), key.to_owned()), (val, ver + 1));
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

    fn kv_put(&self, input: Value) -> Result<Value, HostError> {
        let req: KvPutReq = decode(input)?;
        self.put_kv(&req.namespace, &req.key, req.value);
        Ok(Value::Null)
    }

    fn kv_batch(&self, input: Value) -> Result<Value, HostError> {
        let req: KvBatchReq = decode(input)?;
        let mut guard = self.kv.lock().unwrap_or_else(|e| e.into_inner());
        let mut versions = Vec::with_capacity(req.ops.len());
        for op in req.ops {
            match op {
                KvBatchOp::Put {
                    namespace,
                    key,
                    value,
                    ..
                } => {
                    let cur = guard
                        .get(&(namespace.clone(), key.clone()))
                        .map_or(0, |(_, v)| *v);
                    guard.insert((namespace, key), (value, cur + 1));
                    versions.push(cur + 1);
                }
                KvBatchOp::Delete { namespace, key, .. } => {
                    guard.remove(&(namespace, key));
                    versions.push(0);
                }
            }
        }
        encode(&KvBatchRes {
            applied: true,
            versions,
            conflicts: Vec::new(),
        })
    }

    fn complete(&self) -> Result<Value, HostError> {
        let res = self
            .completions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop_front()
            .ok_or_else(|| HostError::new("no_completion", "no completion queued"))?;
        encode(&res)
    }

    fn run_exec(&self) -> Result<Value, HostError> {
        let res = self
            .execs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop_front()
            .ok_or_else(|| HostError::new("no_exec", "no exec queued"))?;
        encode(&res)
    }
}

impl Host for PromptTestHost {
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
        let out = match topic {
            topics::AGENT_SYSTEM_PROMPT => {
                self.system_prompt_emits.fetch_add(1, Ordering::SeqCst);
                if let Some(hook) = &self.system_prompt_hook
                    && let Ok(payload) = decode::<SystemPromptPayload>(data.clone())
                {
                    encode(&hook(payload))
                } else {
                    Ok(data)
                }
            }
            topics::AGENT_PRE_MODEL => {
                if let Ok(payload) = decode::<PreModelPayload>(data.clone()) {
                    self.pre_model_payloads
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(payload);
                }
                Ok(data)
            }
            _ => Ok(data),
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

fn named_tool(name: &str) -> ToolDef {
    ToolDef {
        name: name.to_owned(),
        description: String::new(),
        parameters: json!({}),
    }
}

fn turn_req(provider: &str, prompt: &str) -> RunTurnReq {
    RunTurnReq {
        session_id: "s1".to_owned(),
        prompt: prompt.to_owned(),
        images: Vec::new(),
        model_config: ModelConfig {
            provider: provider.to_owned(),
            model: "test-model".to_owned(),
            base_url: None,
            api_key: None,
            max_tokens: None,
            reasoning_effort: None,
        },
        max_steps: 6,
        step_budget: None,
    }
}

fn push_two_step_run(host: &PromptTestHost) {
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
        content: "done".to_owned(),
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
            backend_used: "isolate".to_owned(),
        });
}

#[test]
fn base_prompt_matches_tool_list_and_verification_hint() {
    let empty = system_prompt::base_prompt(&[]);
    assert!(empty.contains("and use code_exec when you need to run code."));
    assert!(
        empty.contains(
            "Available tools: read_file, write_file, edit_file, list_files, search_files, code_exec."
        )
    );

    let with_shell =
        system_prompt::base_prompt(&[named_tool("read_file"), named_tool("run_command")]);
    assert!(with_shell.contains("and use run_command to verify your work."));
    assert!(with_shell.contains("Available tools: read_file, run_command."));
}

#[test]
fn build_joins_non_empty_trimmed_sections_with_single_newline() {
    let host = PromptTestHost {
        system_prompt_hook: Some(Box::new(|mut payload| {
            payload.sections.push(SystemPromptSection {
                plugin_id: "p1".to_owned(),
                text: "  Section A  ".to_owned(),
            });
            payload.sections.push(SystemPromptSection {
                plugin_id: "p2".to_owned(),
                text: "   \n  ".to_owned(),
            });
            payload.sections.push(SystemPromptSection {
                plugin_id: "p3".to_owned(),
                text: "Section B".to_owned(),
            });
            payload
        })),
        ..PromptTestHost::default()
    };
    let tools = [named_tool("code_exec")];
    let built = block_on(system_prompt::build(&host, "s1", &tools));
    let expected = format!(
        "{}\nSection A\nSection B",
        system_prompt::base_prompt(&tools)
    );
    assert_eq!(built, expected);
}

#[test]
fn durable_loop_emits_system_prompt_only_on_turn_one_and_passes_base_prompt_to_pre_model() {
    let host = PromptTestHost {
        system_prompt_hook: Some(Box::new(|mut payload| {
            payload.sections.push(SystemPromptSection {
                plugin_id: "nacho.projects".to_owned(),
                text: "Active project: demo at /work/demo.".to_owned(),
            });
            payload
        })),
        ..PromptTestHost::default()
    };
    push_two_step_run(&host);
    let res = block_on(driver::run_turn(&host, turn_req("openai-compatible", "hi"))).unwrap();
    assert!(matches!(res.phase, LoopPhase::Completed { .. }));
    assert_eq!(host.system_prompt_emits.load(Ordering::SeqCst), 1);

    let payloads = host.pre_model_payloads.lock().unwrap().clone();
    assert_eq!(payloads.len(), 3);
    let expected_base = system_prompt::base_prompt(&[named_tool("code_exec")]);
    let expected_head = format!("{expected_base}\nActive project: demo at /work/demo.");
    assert_eq!(payloads[0].phase, PreModelPhase::BeforeStep);
    assert_eq!(payloads[0].head_system_prompt.as_deref(), Some(expected_head.as_str()));
    assert_eq!(payloads[0].base_system_prompt.as_deref(), Some(expected_base.as_str()));
    assert_eq!(payloads[1].phase, PreModelPhase::BeforeStep);
    assert_eq!(payloads[1].base_system_prompt.as_deref(), Some(expected_base.as_str()));
    assert_eq!(payloads[2].phase, PreModelPhase::BeforeFinish);
    assert_eq!(payloads[2].base_system_prompt, None);

    host.completions.lock().unwrap().push_back(CompleteRes {
        content: "turn two".to_owned(),
        tool_calls: Vec::new(),
        finish_reason: "stop".to_owned(),
        usage: None,
    });
    let res2 = block_on(driver::run_turn(
        &host,
        turn_req("openai-compatible", "second turn"),
    ))
    .unwrap();
    assert!(matches!(res2.phase, LoopPhase::Completed { .. }));
    assert_eq!(host.system_prompt_emits.load(Ordering::SeqCst), 1);
}

#[test]
fn mock_provider_passes_none_base_system_prompt_to_pre_model() {
    let host = PromptTestHost::default();
    host.completions.lock().unwrap().push_back(CompleteRes {
        content: "ok".to_owned(),
        tool_calls: Vec::new(),
        finish_reason: "stop".to_owned(),
        usage: None,
    });
    let _ = block_on(driver::run_turn(&host, turn_req("mock", "hello"))).unwrap();
    assert_eq!(host.system_prompt_emits.load(Ordering::SeqCst), 0);
    let payloads = host.pre_model_payloads.lock().unwrap().clone();
    assert!(!payloads.is_empty());
    for payload in payloads {
        assert_eq!(payload.head_system_prompt, None);
        assert_eq!(payload.base_system_prompt, None);
    }
}

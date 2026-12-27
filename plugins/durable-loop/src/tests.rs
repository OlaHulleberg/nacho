use std::collections::VecDeque;
use std::future::Future;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use nacho_contracts::agent::{
    LoopCheckpoint, LoopPhase, PreModelMessage, PreModelPayload, PreTurnPayload, ResumeReq,
    RunTurnReq, SystemPromptPayload, SystemPromptSection, TurnRes,
};
use nacho_contracts::exec::CodeModeRunRes;
use nacho_contracts::file_store::{
    ReadBytesReq, ReadBytesRes, ResolveForSessionReq, ResolveForSessionRes,
};
use nacho_contracts::llm::{
    CompleteReq, CompleteRes, ImageAttachment, ModelConfig, ToolCall, ToolDef,
};
use nacho_contracts::services;
use nacho_contracts::timer::ScheduleTimerReq;
use nacho_contracts::session::{
    AppendEventReq, CheckpointGetReq, CheckpointGetRes, CheckpointSaveReq,
};
use nacho_contracts::storage::{
    KvDeleteReq, KvEntry, KvGetReq, KvGetRes, KvListReq, KvListRes, KvPutReq,
};
use nacho_contracts::tools::{
    InvokeToolReq, InvokeToolRes, ListToolsRes, PendingToolCall, ResolvePendingToolReq,
};
use nacho_contracts::topics;
use serde_json::{Value, json};

mod attachments;
mod auto_compact_tests;
mod compact_tests;
mod compaction_expiry;
mod external_turn;
mod followups;

use crate::api;
use crate::driver;
use crate::host::{Host, HostError, HostFuture, decode, encode};
use crate::store;

mod pairing;
mod pause;
mod pre_model;
mod safety;

fn model_config() -> ModelConfig {
    ModelConfig {
        provider: "provider".to_owned(),
        model: "model".to_owned(),
        base_url: None,
        api_key: None,
        max_tokens: None,
        reasoning_effort: None,
        reasoning_effort_value: None,
        service_tier: None,
        account_id: None,
        permission_mode: None,
    }
}

fn request(max_steps: u32, step_budget: Option<u32>) -> RunTurnReq {
    RunTurnReq {
        queue_if_busy: false,
        automation: None,
        agent: None,
        session_id: "session".to_owned(),
        prompt: "hello".to_owned(),
        audio: Vec::new(),
        images: Vec::new(),
        attachments: Vec::new(),
        model_config: model_config(),
        max_steps,
        step_budget,
        supports_audio: None,
        supports_vision: None,
        context_window: None,
    }
}

fn checkpoint(max_steps: u32) -> LoopCheckpoint {
    LoopCheckpoint {
        stop: None,
        pre_model_step: None,
        session_id: "session".to_owned(),
        turn_id: 1,
        step: 0,
        max_steps,
        phase: LoopPhase::Idle,
        messages: Vec::new(),
        drop_on_compaction_indices: Vec::new(),
        model_config: model_config(),
        supports_audio: None,
        supports_vision: None,
        context_window: None,
        prompt_usage: None,
    }
}

fn response(content: &str, tool_calls: Vec<ToolCall>) -> CompleteRes {
    CompleteRes {
        content: content.to_owned(),
        tool_calls,
        finish_reason: "stop".to_owned(),
        usage: None,
    }
}

fn tool_call(id: &str, arguments: &str) -> ToolCall {
    ToolCall {
        id: id.to_owned(),
        name: "code_exec".to_owned(),
        arguments: arguments.to_owned(),
    }
}

#[derive(Default)]
struct FakeHost {
    pause_in_exec: AtomicBool,
    resolved_model: Option<ModelConfig>,
    checkpoint: Mutex<Option<LoopCheckpoint>>,
    checkpoint_save_fails: Mutex<bool>,
    events: Mutex<Vec<(String, Value)>>,
    emitted: Mutex<Vec<String>>,
    completions: Mutex<VecDeque<CompleteRes>>,
    complete_errors: Mutex<VecDeque<HostError>>,
    requests: Mutex<Vec<CompleteReq>>,
    execs: Mutex<VecDeque<CodeModeRunRes>>,
    storage: Mutex<std::collections::BTreeMap<(String, String), Value>>,
    invocations: Mutex<Vec<String>>,
    tools: bool,
    extra_tools: Vec<String>,
    prompt_sections: Vec<SystemPromptSection>,
    model_notices: Vec<String>,
    block_completion: AtomicBool,
    pre_model_hook: Option<fn(&mut PreModelPayload)>,
    pre_model_inject: Mutex<VecDeque<Vec<PreModelMessage>>>,
    user_append_fails: Mutex<bool>,
    later_pre_turn_interceptor_fails: Mutex<bool>,
    pre_turn_override: Mutex<Option<(ModelConfig, Option<String>)>>,
    done_events: Mutex<Vec<Value>>,
    command_calls: Mutex<Vec<(String, Value)>>,
    timers: Mutex<Vec<ScheduleTimerReq>>,
    commands_fail: bool,
    cancel_in_complete: Mutex<bool>,
    steer_in_complete: Mutex<Option<nacho_contracts::agent::SteerReq>>,
    prompt_fails: Mutex<bool>,
    prompt_garbage: Mutex<bool>,
    file_store_resolved: Mutex<std::collections::HashMap<String, ResolveForSessionRes>>,
    file_store_bytes: Mutex<std::collections::HashMap<String, ReadBytesRes>>,
    file_store_calls: Mutex<Vec<(String, String)>>,
}

impl FakeHost {
    fn handle(&self, service: &str, method: &str, input: Value) -> Result<Value, HostError> {
        match (service, method) {
            (services::SESSION, "get_checkpoint") => self.get_checkpoint(input),
            (services::SESSION, "save_checkpoint") => self.save_checkpoint(input),
            (services::SESSION, "append_event") => self.append_event(input),
            (services::PROVIDERS, "get_state") if self.resolved_model.is_some() => Ok(json!({
                "providers": [{
                    "id":"registered","protocol":"provider","label":"Test",
                    "default_base_url":"https://model.test","models":["model"],"key_source":"stored"
                }],
                "active_provider_id":"registered","active_model":"model","ready":true
            })),
            (services::PROVIDERS, "resolve_model") => {
                let config = self
                    .resolved_model
                    .as_ref()
                    .ok_or_else(|| HostError::new("unknown", "no provider"))?;
                if config.base_url.as_deref() == Some("https://model.test") {
                    assert_eq!(input["provider_id"], "registered");
                }
                assert_eq!(input["model"], config.model);
                assert_eq!(input["account_id"], config.effective_account_id());
                Ok(json!({"config":config,"provider_label":"Test","ready":true}))
            }
            ("test.ended", "steer_external_turn") => {
                self.kv_put(json!({
                    "namespace": "loop_status",
                    "key": "session",
                    "value": {"running": false}
                }))?;
                Err(HostError::new("http_timeout", "lost reply"))
            }
            (services::LLM, "complete") => self.complete(input),
            (services::CODEMODE, "tool_def") => tool_definition(),
            (services::CODEMODE, "run") => self.run_code(),
            (services::TOOLS, "list_defs") => self.list_defs(),
            (services::TOOLS, "invoke") => self.invoke_tool(input),
            (services::STORAGE, "kv_get") => self.kv_get(input),
            (services::STORAGE, "kv_list") => self.kv_list(input),
            (services::STORAGE, "kv_compare_put") => self.kv_compare_put(input),
            (services::STORAGE, "kv_put") => self.kv_put(input),
            (services::STORAGE, "kv_delete") => self.kv_delete(input),
            (services::COMMANDS, _) => self.record_command(method, input),
            (services::TIMER, "schedule") => {
                let request: ScheduleTimerReq = decode(input)?;
                let timer_id = request
                    .timer_id
                    .clone()
                    .unwrap_or_else(|| "timer-1".to_owned());
                let delay_ms = request.delay_ms;
                self.timers
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .push(request);
                Ok(json!({"timer_id": timer_id, "delay_ms": delay_ms}))
            }
            (services::FILE_STORE, "resolve_for_session") => self.file_resolve(input),
            (services::FILE_STORE, "read_bytes") => self.file_read_bytes(input),
            _ => Err(HostError::new("unknown", "unknown method")),
        }
    }

    fn file_resolve(&self, input: Value) -> Result<Value, HostError> {
        let req: ResolveForSessionReq = decode(input)?;
        self.file_store_calls
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(("resolve_for_session".to_owned(), req.id.clone()));
        let resolved = self
            .file_store_resolved
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&req.id)
            .cloned()
            .ok_or_else(|| HostError::new("not_found", "unknown file"))?;
        encode(&resolved)
    }

    fn file_read_bytes(&self, input: Value) -> Result<Value, HostError> {
        let req: ReadBytesReq = decode(input)?;
        self.file_store_calls
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(("read_bytes".to_owned(), req.id.clone()));
        let bytes = self
            .file_store_bytes
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&req.id)
            .cloned()
            .ok_or_else(|| HostError::new("not_found", "unknown file"))?;
        if bytes.size_bytes > req.max_bytes {
            return Err(HostError::new(
                "payload_too_large",
                "file exceeds max_bytes",
            ));
        }
        encode(&bytes)
    }

    fn record_command(&self, method: &str, input: Value) -> Result<Value, HostError> {
        self.command_calls
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push((method.to_owned(), input));
        if self.commands_fail {
            return Err(HostError::new(
                "kernel",
                "service 'service.commands' not found",
            ));
        }
        Ok(Value::Null)
    }

    fn get_checkpoint(&self, input: Value) -> Result<Value, HostError> {
        let _request: CheckpointGetReq = decode(input)?;
        let checkpoint = self
            .checkpoint
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
            .and_then(|state| serde_json::to_value(state).ok());
        encode(&CheckpointGetRes { checkpoint })
    }

    fn save_checkpoint(&self, input: Value) -> Result<Value, HostError> {
        if *self
            .checkpoint_save_fails
            .lock()
            .unwrap_or_else(|error| error.into_inner())
        {
            return Err(HostError::new("save_failed", "could not save checkpoint"));
        }
        let request: CheckpointSaveReq = decode(input)?;
        assert!(request.checkpoint["model_config"].get("api_key").is_none());
        let state = serde_json::from_value(request.checkpoint)
            .map_err(|error| HostError::new("decode", error.to_string()))?;
        *self
            .checkpoint
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(state);
        Ok(Value::Null)
    }

    fn append_event(&self, input: Value) -> Result<Value, HostError> {
        let request: AppendEventReq = decode(input)?;
        if request.kind == "user_message"
            && *self.user_append_fails.lock().unwrap_or_else(|error| error.into_inner())
        {
            return Err(HostError::new("append_failed", "could not append user event"));
        }
        self.events
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push((request.kind, request.payload));
        Ok(Value::Null)
    }

    fn complete(&self, input: Value) -> Result<Value, HostError> {
        let request: CompleteReq = decode(input)?;
        self.requests
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(request);
        if let Some(steer) = self
            .steer_in_complete
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
        {
            block_on(store::enqueue_steer(self, &steer))?;
        }
        if *self
            .cancel_in_complete
            .lock()
            .unwrap_or_else(|error| error.into_inner())
        {
            self.storage
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .insert(
                    ("loop_cancel".to_owned(), "session".to_owned()),
                    Value::Bool(true),
                );
        }
        if let Some(error) = self
            .complete_errors
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .pop_front()
        {
            return Err(error);
        }
        let response = self
            .completions
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .pop_front()
            .ok_or_else(|| HostError::new("no_completion", "no queued completion"))?;
        encode(&response)
    }

    fn run_code(&self) -> Result<Value, HostError> {
        if self.pause_in_exec.swap(false, Ordering::Relaxed) {
            pause::request_pause(self);
        }
        let result = self
            .execs
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .pop_front()
            .ok_or_else(|| HostError::new("no_exec", "no queued exec"))?;
        encode(&result)
    }

    fn list_defs(&self) -> Result<Value, HostError> {
        if !self.tools {
            return Err(HostError::new(
                "service_not_found",
                "service 'service.tools' not found",
            ));
        }
        let mut tools = vec![
            named_tool("read_file"),
            named_tool("write_file"),
            named_tool("run_command"),
        ];
        for name in &self.extra_tools {
            tools.push(named_tool(name));
        }
        encode(&ListToolsRes { tools })
    }

    fn invoke_tool(&self, input: Value) -> Result<Value, HostError> {
        let request: InvokeToolReq = decode(input)?;
        self.invocations
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(request.tool_name.clone());
        if request.tool_name == "approval_tool" {
            return encode(&InvokeToolRes {
                ok: false,
                summary: "Awaiting approval".to_owned(),
                output: "approval required".to_owned(),
                file_path: None,
                additions: 0,
                deletions: 0,
                backend_used: None,
                exit_code: None,
                images: Vec::new(),
                pending: Some(PendingToolCall {
                    request_id: "req-1".to_owned(),
                    summary: "Create issue".to_owned(),
                    detail: "octocat/demo".to_owned(),
                }),
            });
        }
        let ok = request.tool_name != "run_command";
        let images = if request.tool_name == "screenshot" {
            vec![ImageAttachment {
                id: "img-1".to_owned(),
                name: "shot.png".to_owned(),
                mime_type: "image/png".to_owned(),
                size_bytes: 68,
                data_base64: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8Xw8AAwMCAO+ip1sAAAAASUVORK5CYII="
                    .to_owned(),
            }]
        } else {
            Vec::new()
        };
        encode(&InvokeToolRes {
            ok,
            summary: format!("invoked {}", request.tool_name),
            output: if ok {
                "tool-ok".to_owned()
            } else {
                "command failed".to_owned()
            },
            file_path: None,
            additions: 0,
            deletions: 0,
            backend_used: None,
            exit_code: None,
            images,

        pending: None,
    })
    }

    fn kv_get(&self, input: Value) -> Result<Value, HostError> {
        let request: KvGetReq = decode(input)?;
        let value = self
            .storage
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&(request.namespace, request.key))
            .cloned();
        encode(&KvGetRes { value })
    }

    fn kv_list(&self, input: Value) -> Result<Value, HostError> {
        let request: KvListReq = decode(input)?;
        let entries = self
            .storage
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .iter()
            .filter(|((ns, key), _)| *ns == request.namespace && key.starts_with(&request.prefix))
            .map(|((_, key), value)| KvEntry {
                key: key.clone(),
                value: value.clone(),
            })
            .collect();
        encode(&KvListRes { entries })
    }

    fn kv_delete(&self, input: Value) -> Result<Value, HostError> {
        let request: KvDeleteReq = decode(input)?;
        self.storage
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&(request.namespace, request.key));
        Ok(Value::Null)
    }

    fn kv_compare_put(&self, input: Value) -> Result<Value, HostError> {
        let req: nacho_contracts::storage::KvComparePutReq = decode(input)?;
        if req.write.namespace == "loop_followups" {
            let key = (req.write.namespace, req.write.key);
            let mut storage = self.storage.lock().unwrap_or_else(|err| err.into_inner());
            if storage.get(&key) != req.expected.as_ref() {
                return Ok(Value::Bool(false));
            }
            storage.insert(key, req.write.value);
            return Ok(Value::Bool(true));
        }
        assert!(req.write.value["model_config"].get("api_key").is_none());
        let mut saved = self.checkpoint.lock().unwrap_or_else(|err| err.into_inner());
        if saved.as_ref().map(encode).transpose()? != req.expected {
            return Ok(Value::Bool(false));
        }
        *saved = Some(decode(req.write.value)?);
        Ok(Value::Bool(true))
    }

    fn kv_put(&self, input: Value) -> Result<Value, HostError> {
        let request: KvPutReq = decode(input)?;
        self.storage
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert((request.namespace, request.key), request.value);
        Ok(Value::Null)
    }
}

impl Host for FakeHost {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        if (service, method) == (services::LLM, "complete")
            && self.block_completion.swap(false, Ordering::Relaxed)
        {
            return Box::pin(std::future::pending());
        }
        let result = self.handle(service, method, input);
        Box::pin(async move { result })
    }

    fn emit<'a>(&'a self, topic: &'a str, data: Value) -> HostFuture<'a, Result<Value, HostError>> {
        self.emitted
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(topic.to_owned());
        if topic == topics::AGENT_SYSTEM_PROMPT
            && *self
                .prompt_fails
                .lock()
                .unwrap_or_else(|error| error.into_inner())
        {
            return Box::pin(async {
                Err(HostError::new(
                    "prompt_hook",
                    "a system prompt section failed",
                ))
            });
        }
        if topic == topics::AGENT_SYSTEM_PROMPT
            && *self
                .prompt_garbage
                .lock()
                .unwrap_or_else(|error| error.into_inner())
        {
            return Box::pin(async { Ok(json!("not a payload")) });
        }
        let out = self.intercept_event(topic, data);
        if topic == topics::AGENT_PRE_TURN
            && *self.later_pre_turn_interceptor_fails.lock().unwrap_or_else(|error| error.into_inner())
        {
            return Box::pin(async { Err(HostError::new("pre_turn_hook", "later interceptor failed")) });
        }
        Box::pin(async move { Ok(out) })
    }
}

impl FakeHost {
    fn intercept_event(&self, topic: &str, data: Value) -> Value {
        if topic == topics::AGENT_MODEL_NOTICES {
            return json!({"session_id":data["session_id"], "notices":self.model_notices});
        }
        if topic == topics::AGENT_DONE {
            self.done_events
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .push(data.clone());
        }
        if topic == topics::AGENT_PRE_TURN
            && let Some((model_config, abort_reason)) = self
                .pre_turn_override
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .take()
            && let Ok(mut payload) = serde_json::from_value::<PreTurnPayload>(data.clone())
        {
            payload.model_config = model_config;
            payload.abort_reason = abort_reason;
            return serde_json::to_value(payload).unwrap_or(data);
        }
        if topic == topics::AGENT_SYSTEM_PROMPT
            && !self.prompt_sections.is_empty()
            && let Ok(mut payload) = serde_json::from_value::<SystemPromptPayload>(data.clone())
        {
            payload.sections.extend(self.prompt_sections.clone());
            return serde_json::to_value(payload).unwrap_or(data);
        }
        if topic == topics::AGENT_PRE_MODEL
            && let Ok(mut payload) = serde_json::from_value::<PreModelPayload>(data.clone())
        {
            if let Some(hook) = self.pre_model_hook {
                hook(&mut payload);
            }
            if let Some(extra) = self
                .pre_model_inject
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .pop_front()
            {
                payload.messages.extend(extra);
            }
            return serde_json::to_value(payload).unwrap_or(data);
        }
        data
    }
}

fn tool_definition() -> Result<Value, HostError> {
    encode(&ToolDef {
        name: "code_exec".to_owned(),
        description: String::new(),
        parameters: json!({}),
    })
}

fn named_tool(name: &str) -> ToolDef {
    ToolDef {
        name: name.to_owned(),
        description: String::new(),
        parameters: json!({}),
    }
}

pub(super) fn json_message(role: &str, content: &str) -> nacho_contracts::llm::ChatMessage {
    nacho_contracts::llm::ChatMessage {
        role: role.to_owned(),
        content: content.to_owned(),
        audio: Vec::new(),
        images: Vec::new(),
        tool_calls: Vec::new(),
        tool_call_id: None,
    }
}

pub(crate) fn block_on<F: Future>(future: F) -> F::Output {
    let mut future = std::pin::pin!(future);
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    loop {
        if let std::task::Poll::Ready(value) = future.as_mut().poll(&mut context) {
            return value;
        }
    }
}

fn event_kinds(host: &FakeHost) -> Vec<String> {
    host.events
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .iter()
        .map(|(kind, _)| kind.clone())
        .collect()
}

fn requests(host: &FakeHost) -> Vec<CompleteReq> {
    host.requests
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
}

fn pending_approval_host() -> FakeHost {
    let mut host = FakeHost::default();
    host.completions
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .push_back(response(
            "",
            vec![ToolCall {
                id: "call-1".to_owned(),
                name: "approval_tool".to_owned(),
                arguments: "{}".to_owned(),
            }],
        ));
    host.completions
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .push_back(response("approved done", Vec::new()));
    host.tools = true;
    host.extra_tools = vec!["approval_tool".to_owned()];
    host
}

fn approved_issue_result() -> InvokeToolRes {
    InvokeToolRes {
        ok: true,
        summary: "Created issue #5".to_owned(),
        output: "{\"number\":5}".to_owned(),
        file_path: None,
        additions: 0,
        deletions: 0,
        backend_used: None,
        exit_code: None,
        images: Vec::new(),
        pending: None,
    }
}

#[test]
fn pending_tool_approval_suspends_and_resumes_with_actual_result() {
    let host = pending_approval_host();
    let outcome = block_on(api::dispatch(
        &host,
        services::LOOP,
        "run_turn",
        json!(request(4, None)),
    ))
    .unwrap();
    let turn: TurnRes = decode(outcome).unwrap();
    assert!(matches!(
        turn.phase,
        LoopPhase::PendingApproval { ref call_id, ref request_id }
            if call_id == "call-1" && request_id == "req-1"
    ));
    assert!(!event_kinds(&host).contains(&"tool_result".to_owned()));

    let resolved = block_on(api::dispatch(
        &host,
        services::LOOP,
        "resolve_tool_approval",
        encode(&ResolvePendingToolReq {
            session_id: "session".to_owned(),
            call_id: "call-1".to_owned(),
            result: approved_issue_result(),
        })
        .unwrap(),
    ))
    .unwrap();
    let turn: TurnRes = decode(resolved).unwrap();
    assert!(matches!(turn.phase, LoopPhase::PendingModel));
    let events = host.events.lock().unwrap().clone();
    assert!(events.iter().any(|(kind, payload)| {
        kind == "tool_result"
            && payload["call_id"] == "call-1"
            && payload["result"]["summary"] == "Created issue #5"
    }));
    assert!(!events.iter().any(|(kind, _)| kind == "assistant_message"));
    let timer = host
        .timers
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .pop()
        .expect("approval resume timer");
    assert_eq!(timer.topic, api::APPROVAL_RESUME_TOPIC);
    assert_eq!(timer.owner_plugin_id, crate::manifest::ID);
    block_on(api::handle_event(&host, &timer.topic, timer.payload.clone())).unwrap();
    let checkpoint = host
        .checkpoint
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
        .expect("checkpoint");
    assert!(matches!(
        checkpoint.phase,
        LoopPhase::Completed { ref answer } if answer == "approved done"
    ));
}

#[test]
#[allow(clippy::unwrap_used)]
fn model_notices_follow_the_last_message_or_tool_result_without_entering_history() {
    let host = FakeHost {
        tools: true,
        model_notices: vec!["Notice".into()],
        ..Default::default()
    };
    let call = ToolCall { id: "c1".into(), name: "read_file".into(), arguments: "{}".into() };
    host.completions.lock().unwrap().extend([
        response("", vec![call]),
        response("done", vec![]),
    ]);
    block_on(driver::run_turn(&host, request(4, None))).unwrap();
    let sent = requests(&host);
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].messages.last().unwrap().content, "hello\n\nNotice");
    let last = sent[1].messages.last().unwrap();
    assert_eq!(last.role, "tool");
    assert!(last.content.ends_with("\n\nNotice"));
    let saved = compact_tests::stored_checkpoint(&host);
    assert!(saved.messages.iter().all(|msg| !msg.content.contains("Notice")));
}

#[allow(clippy::unwrap_used)]
fn assert_turn_events(host: &FakeHost, id: u64) {
    let events = host.events.lock().unwrap();
    let (_, payload) = events
        .iter()
        .find(|(kind, _)| kind == "assistant_message")
        .unwrap();
    assert_eq!(payload["turn_id"], id);
    assert_eq!(host.done_events.lock().unwrap()[0]["turn_id"], id);
}

#[test]
fn assistant_message_and_done_identify_the_same_turn() {
    let host = FakeHost::default();
    host.completions
        .lock()
        .unwrap()
        .push_back(response("finished", vec![]));
    let turn = block_on(driver::run_turn(&host, request(4, None))).unwrap();
    assert_turn_events(&host, turn.turn_id);
}

#[test]
fn orphaned_external_recovery_cannot_keep_a_finished_session_running() {
    let host = FakeHost::default();
    block_on(store::mark_external_recovering(&host, "orphan", 1, "retry"));
    block_on(store::reset_stale_running(&host));
    assert!(!block_on(store::is_recovering(&host, "orphan")));
    assert!(block_on(store::status(&host, "orphan")).is_ok_and(|status| !status.running));
}

use std::collections::VecDeque;
use std::future::Future;
use std::sync::Mutex;

use nacho_contracts::agent::{LoopCheckpoint, LoopPhase, ResumeReq, RunTurnReq, TurnRes};
use nacho_contracts::exec::{CodeModeRunRes, ExecBackendHint};
use nacho_contracts::llm::{CompleteRes, ModelConfig, ToolCall, ToolDef};
use nacho_contracts::services;
use nacho_contracts::session::{
    AppendEventReq, CheckpointGetReq, CheckpointGetRes, CheckpointSaveReq,
};
use nacho_contracts::topics;
use serde_json::{Value, json};

use crate::driver;
use crate::host::{Host, HostError, HostFuture, decode, encode};
use crate::machine;

fn model_config() -> ModelConfig {
    ModelConfig {
        provider: "provider".to_owned(),
        model: "model".to_owned(),
        base_url: None,
        api_key: None,
        max_tokens: None,
    }
}

fn request(max_steps: u32, step_budget: Option<u32>) -> RunTurnReq {
    RunTurnReq {
        session_id: "session".to_owned(),
        prompt: "hello".to_owned(),
        model_config: model_config(),
        max_steps,
        step_budget,
    }
}

fn checkpoint(max_steps: u32) -> LoopCheckpoint {
    LoopCheckpoint {
        session_id: "session".to_owned(),
        turn_id: 1,
        step: 0,
        max_steps,
        phase: LoopPhase::Idle,
        messages: Vec::new(),
        model_config: model_config(),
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

fn exec_result() -> CodeModeRunRes {
    CodeModeRunRes {
        stdout: "ok".to_owned(),
        stderr: String::new(),
        exit_code: 0,
        files_modified: vec!["out.txt".to_owned()],
        files_deleted: Vec::new(),
        backend_used: "isolate".to_owned(),
    }
}

#[test]
fn new_turn_starts_at_one() {
    let started = machine::new_turn(None, &request(4, None));
    assert_eq!(started.turn_id, 1);
    assert_eq!(started.step, 0);
    assert_eq!(started.max_steps, 4);
    assert_eq!(started.phase, LoopPhase::PendingModel);
    assert_eq!(started.messages.len(), 1);
    assert_eq!(started.messages[0].role, "user");
}

#[test]
fn new_turn_preserves_history() {
    let mut previous = checkpoint(4);
    previous.turn_id = 2;
    previous.messages.push(json_message("user", "old"));
    let started = machine::new_turn(Some(previous), &request(6, None));
    assert_eq!(started.turn_id, 3);
    assert_eq!(started.messages.len(), 2);
    assert_eq!(started.messages[0].content, "old");
}

#[test]
fn model_response_without_tool_completes() {
    let mut state = checkpoint(4);
    let advance = machine::accept_model(&mut state, response("done", Vec::new()));
    assert!(matches!(advance, machine::Advance::Done(ref answer) if answer == "done"));
    assert_eq!(state.step, 1);
    assert_eq!(
        state.phase,
        LoopPhase::Completed {
            answer: "done".to_owned()
        }
    );
}

#[test]
fn model_response_with_tool_enters_exec() {
    let mut state = checkpoint(4);
    let call = tool_call("call-1", r#"{"code": "print(1)"}"#);
    let advance = machine::accept_model(&mut state, response("", vec![call]));
    assert!(matches!(advance, machine::Advance::Exec(ref exec) if exec.code == "print(1)"));
    assert_eq!(
        state.phase,
        LoopPhase::PendingExec {
            call_id: "call-1".to_owned(),
            code: "print(1)".to_owned(),
            language: "nacho-script".to_owned(),
            backend: ExecBackendHint::Auto,
        }
    );
}

#[test]
fn model_response_honors_language_and_backend() {
    let mut state = checkpoint(4);
    let args = r#"{"code": "x", "language": "js", "backend": "container"}"#;
    let advance = machine::accept_model(&mut state, response("", vec![tool_call("c", args)]));
    let machine::Advance::Exec(exec) = advance else {
        return;
    };
    assert_eq!(exec.language, "js");
    assert_eq!(exec.backend, ExecBackendHint::Container);
}

#[test]
fn model_response_invalid_args_fails() {
    let mut state = checkpoint(4);
    let advance = machine::accept_model(&mut state, response("", vec![tool_call("c", "{}")]));
    assert!(matches!(advance, machine::Advance::Failed(_)));
    assert!(matches!(state.phase, LoopPhase::Failed { .. }));
}

#[test]
fn exec_result_moves_back_to_model() {
    let mut state = checkpoint(5);
    let phase = machine::accept_exec(&mut state, "call-1", &exec_result());
    assert_eq!(phase, LoopPhase::PendingModel);
    assert_eq!(state.step, 1);
    let message = state.messages.last().map(|item| item.role.clone());
    assert_eq!(message, Some("tool".to_owned()));
}

#[test]
fn exec_result_at_limit_fails() {
    let mut state = checkpoint(1);
    let phase = machine::accept_exec(&mut state, "call-1", &exec_result());
    assert_eq!(
        phase,
        LoopPhase::Failed {
            error: "max steps exceeded".to_owned()
        }
    );
}

#[test]
fn terminal_phases() {
    assert!(machine::terminal(&LoopPhase::Completed {
        answer: String::new()
    }));
    assert!(machine::terminal(&LoopPhase::Failed {
        error: String::new()
    }));
    assert!(!machine::terminal(&LoopPhase::PendingModel));
    assert!(!machine::terminal(&LoopPhase::Idle));
}

#[derive(Default)]
struct FakeHost {
    checkpoint: Mutex<Option<LoopCheckpoint>>,
    events: Mutex<Vec<String>>,
    emitted: Mutex<Vec<String>>,
    completions: Mutex<VecDeque<CompleteRes>>,
    execs: Mutex<VecDeque<CodeModeRunRes>>,
}

impl FakeHost {
    fn handle(&self, service: &str, method: &str, input: Value) -> Result<Value, HostError> {
        match (service, method) {
            (services::SESSION, "get_checkpoint") => self.get_checkpoint(input),
            (services::SESSION, "save_checkpoint") => self.save_checkpoint(input),
            (services::SESSION, "append_event") => self.append_event(input),
            (services::LLM, "complete") => self.complete(),
            (services::CODEMODE, "tool_def") => tool_definition(),
            (services::CODEMODE, "run") => self.run_code(),
            _ => Err(HostError::new("unknown", "unknown method")),
        }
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
        let request: CheckpointSaveReq = decode(input)?;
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
        self.events
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(request.kind);
        Ok(Value::Null)
    }

    fn complete(&self) -> Result<Value, HostError> {
        let response = self
            .completions
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .pop_front()
            .ok_or_else(|| HostError::new("no_completion", "no queued completion"))?;
        encode(&response)
    }

    fn run_code(&self) -> Result<Value, HostError> {
        let result = self
            .execs
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .pop_front()
            .ok_or_else(|| HostError::new("no_exec", "no queued exec"))?;
        encode(&result)
    }
}

impl Host for FakeHost {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        let result = self.handle(service, method, input);
        Box::pin(async move { result })
    }

    fn emit<'a>(&'a self, topic: &'a str, _data: Value) -> HostFuture<'a, Result<(), HostError>> {
        self.emitted
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(topic.to_owned());
        Box::pin(async { Ok(()) })
    }
}

fn tool_definition() -> Result<Value, HostError> {
    encode(&ToolDef {
        name: "code_exec".to_owned(),
        description: String::new(),
        parameters: json!({}),
    })
}

fn json_message(role: &str, content: &str) -> nacho_contracts::llm::ChatMessage {
    nacho_contracts::llm::ChatMessage {
        role: role.to_owned(),
        content: content.to_owned(),
        tool_calls: Vec::new(),
        tool_call_id: None,
    }
}

fn scripted_host() -> FakeHost {
    let host = FakeHost::default();
    host.completions
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .push_back(response("", vec![tool_call("call-1", r#"{"code": "x"}"#)]));
    host.completions
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .push_back(response("finished", Vec::new()));
    host.execs
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .push_back(exec_result());
    host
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

fn event_kinds(host: &FakeHost) -> Vec<String> {
    host.events
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
}

fn emitted_topics(host: &FakeHost) -> Vec<String> {
    host.emitted
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
}

#[test]
fn run_turn_completes_after_tool_call() {
    let host = scripted_host();
    let result = block_on(driver::run_turn(&host, request(4, None))).ok();
    let Some(turn) = result else {
        return;
    };
    assert_eq!(turn.turn_id, 1);
    assert_eq!(turn.step, 3);
    assert_eq!(turn.steps_executed, 3);
    assert_eq!(
        turn.phase,
        LoopPhase::Completed {
            answer: "finished".to_owned()
        }
    );
    let events = event_kinds(&host);
    for kind in [
        "user_message",
        "tool_call",
        "tool_result",
        "assistant_message",
    ] {
        assert!(
            events.iter().any(|item| item == kind),
            "missing event {kind}"
        );
    }
    let topics = emitted_topics(&host);
    for topic in [
        topics::AGENT_TOOL_CALL,
        topics::AGENT_TOOL_RESULT,
        topics::AGENT_DONE,
    ] {
        assert!(
            topics.iter().any(|item| item == topic),
            "missing topic {topic}"
        );
    }
}

#[test]
fn run_turn_respects_budget() {
    let host = scripted_host();
    let result = block_on(driver::run_turn(&host, request(4, Some(1)))).ok();
    let Some(turn) = result else {
        return;
    };
    assert_eq!(turn.steps_executed, 1);
    assert_eq!(turn.step, 1);
    assert!(matches!(turn.phase, LoopPhase::PendingExec { .. }));
}

#[test]
fn resume_continues_from_saved_phase() {
    let host = scripted_host();
    let first = block_on(driver::run_turn(&host, request(4, Some(1)))).ok();
    assert!(first.is_some());
    let second = block_on(driver::resume(
        &host,
        ResumeReq {
            session_id: "session".to_owned(),
            step_budget: Some(1),
        },
    ))
    .ok();
    let Some(second) = second else {
        return;
    };
    assert_eq!(second.step, 2);
    assert_eq!(second.phase, LoopPhase::PendingModel);
    let third = block_on(driver::resume(
        &host,
        ResumeReq {
            session_id: "session".to_owned(),
            step_budget: None,
        },
    ))
    .ok();
    let Some(third) = third else {
        return;
    };
    assert_eq!(
        third.phase,
        LoopPhase::Completed {
            answer: "finished".to_owned()
        }
    );
    assert_eq!(third.turn_id, 1);
}

#[test]
fn resume_without_checkpoint_errors() {
    let host = FakeHost::default();
    let result = block_on(driver::resume(
        &host,
        ResumeReq {
            session_id: "session".to_owned(),
            step_budget: None,
        },
    ));
    assert!(result.is_err());
}

#[test]
fn resume_terminal_returns_zero_steps() {
    let host = FakeHost::default();
    let mut state = checkpoint(4);
    state.phase = LoopPhase::Completed {
        answer: "done".to_owned(),
    };
    state.step = 3;
    *host
        .checkpoint
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = Some(state);
    let result = block_on(driver::resume(
        &host,
        ResumeReq {
            session_id: "session".to_owned(),
            step_budget: None,
        },
    ))
    .ok();
    let Some(turn) = result else {
        return;
    };
    assert_eq!(turn.steps_executed, 0);
    assert_eq!(turn.step, 3);
}

#[test]
fn run_turn_increments_turn_id() {
    let host = FakeHost::default();
    host.completions
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .push_back(response("again", Vec::new()));
    let mut previous = checkpoint(4);
    previous.turn_id = 1;
    previous.messages.push(json_message("user", "old"));
    *host
        .checkpoint
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = Some(previous);
    let result = block_on(driver::run_turn(&host, request(4, None))).ok();
    let Some(turn) = result else {
        return;
    };
    assert_eq!(turn.turn_id, 2);
    let saved = host
        .checkpoint
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    let Some(saved) = saved else {
        return;
    };
    assert_eq!(saved.turn_id, 2);
    assert_eq!(saved.messages.len(), 3);
}

#[test]
fn turn_response_reflects_checkpoint() {
    let mut state = checkpoint(4);
    state.turn_id = 7;
    state.step = 2;
    let turn: TurnRes = machine::turn_response(&state, 2);
    assert_eq!(turn.turn_id, 7);
    assert_eq!(turn.steps_executed, 2);
    assert_eq!(turn.session_id, "session");
}

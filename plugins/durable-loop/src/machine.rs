use nacho_contracts::agent::{LoopCheckpoint, LoopPhase, RunTurnReq, TurnRes};
use nacho_contracts::exec::{CodeModeRunRes, ExecBackendHint};
use nacho_contracts::llm::{ChatMessage, CompleteRes, ToolCall};
use serde::Deserialize;

const CODE_EXEC: &str = "code_exec";
const DEFAULT_LANGUAGE: &str = "nacho-script";
const MAX_STEPS_ERROR: &str = "max steps exceeded";

pub(crate) struct ExecCall {
    pub call_id: String,
    pub code: String,
    pub language: String,
    pub backend: ExecBackendHint,
}

pub(crate) enum Advance {
    Exec(ExecCall),
    Done(String),
    Failed(String),
}

#[derive(Deserialize)]
struct ToolArgs {
    code: String,
    #[serde(default)]
    language: Option<String>,
    #[serde(default)]
    backend: Option<ExecBackendHint>,
}

pub(crate) fn new_turn(previous: Option<LoopCheckpoint>, request: &RunTurnReq) -> LoopCheckpoint {
    let turn_id = previous
        .as_ref()
        .map_or(1, |checkpoint| checkpoint.turn_id + 1);
    let messages = previous
        .map(|checkpoint| checkpoint.messages)
        .unwrap_or_default();
    let mut checkpoint = LoopCheckpoint {
        session_id: request.session_id.clone(),
        turn_id,
        step: 0,
        max_steps: request.max_steps,
        phase: LoopPhase::PendingModel,
        messages,
        model_config: request.model_config.clone(),
    };
    checkpoint.messages.push(ChatMessage {
        role: "user".to_owned(),
        content: request.prompt.clone(),
        tool_calls: Vec::new(),
        tool_call_id: None,
    });
    checkpoint
}

pub(crate) fn terminal(phase: &LoopPhase) -> bool {
    matches!(
        phase,
        LoopPhase::Completed { .. } | LoopPhase::Failed { .. }
    )
}

pub(crate) fn turn_response(checkpoint: &LoopCheckpoint, steps_executed: u32) -> TurnRes {
    TurnRes {
        session_id: checkpoint.session_id.clone(),
        turn_id: checkpoint.turn_id,
        step: checkpoint.step,
        phase: checkpoint.phase.clone(),
        steps_executed,
    }
}

pub(crate) fn accept_model(checkpoint: &mut LoopCheckpoint, response: CompleteRes) -> Advance {
    checkpoint.messages.push(assistant_message(&response));
    checkpoint.step += 1;
    match response
        .tool_calls
        .iter()
        .find(|call| call.name == CODE_EXEC)
    {
        Some(call) => start_exec(checkpoint, call),
        None => complete(checkpoint, response.content),
    }
}

pub(crate) fn accept_exec(
    checkpoint: &mut LoopCheckpoint,
    call_id: &str,
    result: &CodeModeRunRes,
) -> LoopPhase {
    checkpoint.messages.push(ChatMessage {
        role: "tool".to_owned(),
        content: serde_json::to_string(result).unwrap_or_default(),
        tool_calls: Vec::new(),
        tool_call_id: Some(call_id.to_owned()),
    });
    checkpoint.step += 1;
    checkpoint.phase = if checkpoint.step >= checkpoint.max_steps {
        LoopPhase::Failed {
            error: MAX_STEPS_ERROR.to_owned(),
        }
    } else {
        LoopPhase::PendingModel
    };
    checkpoint.phase.clone()
}

fn assistant_message(response: &CompleteRes) -> ChatMessage {
    ChatMessage {
        role: "assistant".to_owned(),
        content: response.content.clone(),
        tool_calls: response.tool_calls.clone(),
        tool_call_id: None,
    }
}

fn start_exec(checkpoint: &mut LoopCheckpoint, call: &ToolCall) -> Advance {
    match parse_call(call) {
        Ok(exec) => {
            checkpoint.phase = LoopPhase::PendingExec {
                call_id: exec.call_id.clone(),
                code: exec.code.clone(),
                language: exec.language.clone(),
                backend: exec.backend,
            };
            Advance::Exec(exec)
        }
        Err(error) => fail(checkpoint, error),
    }
}

fn complete(checkpoint: &mut LoopCheckpoint, answer: String) -> Advance {
    checkpoint.phase = LoopPhase::Completed {
        answer: answer.clone(),
    };
    Advance::Done(answer)
}

fn fail(checkpoint: &mut LoopCheckpoint, error: String) -> Advance {
    checkpoint.phase = LoopPhase::Failed {
        error: error.clone(),
    };
    Advance::Failed(error)
}

fn parse_call(call: &ToolCall) -> Result<ExecCall, String> {
    let args: ToolArgs = serde_json::from_str(&call.arguments)
        .map_err(|error| format!("invalid code_exec arguments: {error}"))?;
    Ok(ExecCall {
        call_id: call.id.clone(),
        code: args.code,
        language: args.language.unwrap_or_else(|| DEFAULT_LANGUAGE.to_owned()),
        backend: args.backend.unwrap_or_default(),
    })
}

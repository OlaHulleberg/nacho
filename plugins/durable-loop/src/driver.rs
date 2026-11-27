use nacho_contracts::agent::{LoopCheckpoint, LoopPhase, ResumeReq, RunTurnReq, TurnRes};
use nacho_contracts::exec::{CodeModeRunReq, CodeModeRunRes};
use nacho_contracts::llm::{CompleteReq, CompleteRes, ToolDef};
use nacho_contracts::{services, topics};
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_json};
use crate::machine::{self, Advance, ExecCall};
use crate::store;

pub(crate) async fn run_turn<H: Host>(host: &H, request: RunTurnReq) -> Result<TurnRes, HostError> {
    let previous = store::load(host, &request.session_id).await?;
    let checkpoint = machine::new_turn(previous, &request);
    store::save(host, &checkpoint).await?;
    let payload = json!({"role": "user", "content": request.prompt});
    store::append(host, &request.session_id, "user_message", payload).await?;
    drive(host, checkpoint, request.step_budget).await
}

pub(crate) async fn resume<H: Host>(host: &H, request: ResumeReq) -> Result<TurnRes, HostError> {
    let checkpoint = store::load(host, &request.session_id)
        .await?
        .ok_or_else(|| {
            HostError::new(
                "no_checkpoint",
                format!("no checkpoint for session {}", request.session_id),
            )
        })?;
    if machine::terminal(&checkpoint.phase) {
        return Ok(machine::turn_response(&checkpoint, 0));
    }
    drive(host, checkpoint, request.step_budget).await
}

async fn drive<H: Host>(
    host: &H,
    mut checkpoint: LoopCheckpoint,
    budget: Option<u32>,
) -> Result<TurnRes, HostError> {
    let mut steps = 0;
    while !machine::terminal(&checkpoint.phase) && within_budget(budget, steps) {
        if !step_once(host, &mut checkpoint).await? {
            break;
        }
        steps += 1;
    }
    Ok(machine::turn_response(&checkpoint, steps))
}

fn within_budget(budget: Option<u32>, steps: u32) -> bool {
    budget.is_none_or(|limit| steps < limit)
}

async fn step_once<H: Host>(host: &H, checkpoint: &mut LoopCheckpoint) -> Result<bool, HostError> {
    match checkpoint.phase.clone() {
        LoopPhase::PendingModel => model_step(host, checkpoint).await?,
        LoopPhase::PendingExec {
            call_id,
            code,
            language,
            backend,
        } => {
            let call = ExecCall {
                call_id,
                code,
                language,
                backend,
            };
            exec_step(host, checkpoint, call).await?;
        }
        _ => return Ok(false),
    }
    Ok(true)
}

async fn model_step<H: Host>(host: &H, checkpoint: &mut LoopCheckpoint) -> Result<(), HostError> {
    let tool: ToolDef = call_json(host, services::CODEMODE, "tool_def", &Value::Null).await?;
    let request = CompleteReq {
        config: checkpoint.model_config.clone(),
        messages: checkpoint.messages.clone(),
        tools: vec![tool],
    };
    let response: CompleteRes = call_json(host, services::LLM, "complete", &request).await?;
    let advance = machine::accept_model(checkpoint, response);
    persist_model(host, checkpoint, advance).await
}

async fn persist_model<H: Host>(
    host: &H,
    checkpoint: &LoopCheckpoint,
    advance: Advance,
) -> Result<(), HostError> {
    store::save(host, checkpoint).await?;
    match advance {
        Advance::Exec(call) => on_tool_call(host, checkpoint, call).await,
        Advance::Done(answer) => on_done(host, checkpoint, answer).await,
        Advance::Failed(error) => on_failure(host, checkpoint, error).await,
    }
}

async fn on_tool_call<H: Host>(
    host: &H,
    checkpoint: &LoopCheckpoint,
    call: ExecCall,
) -> Result<(), HostError> {
    let payload = json!({
        "call_id": call.call_id,
        "code": call.code,
        "language": call.language,
        "backend": call.backend
    });
    store::append(host, &checkpoint.session_id, "tool_call", payload.clone()).await?;
    let _ = host.emit(topics::AGENT_TOOL_CALL, payload).await;
    let _ = host
        .emit(topics::AGENT_STEP, step_payload(checkpoint))
        .await;
    Ok(())
}

async fn on_done<H: Host>(
    host: &H,
    checkpoint: &LoopCheckpoint,
    answer: String,
) -> Result<(), HostError> {
    let event = json!({"role": "assistant", "content": &answer});
    store::append(host, &checkpoint.session_id, "assistant_message", event).await?;
    let payload = json!({
        "session_id": &checkpoint.session_id,
        "turn_id": checkpoint.turn_id,
        "answer": answer
    });
    let _ = host.emit(topics::AGENT_DONE, payload).await;
    Ok(())
}

async fn on_failure<H: Host>(
    host: &H,
    checkpoint: &LoopCheckpoint,
    error: String,
) -> Result<(), HostError> {
    let event = json!({"role": "system", "content": &error});
    store::append(host, &checkpoint.session_id, "error", event).await?;
    let payload = json!({
        "session_id": &checkpoint.session_id,
        "turn_id": checkpoint.turn_id,
        "error": error
    });
    let _ = host.emit(topics::AGENT_DONE, payload).await;
    Ok(())
}

async fn exec_step<H: Host>(
    host: &H,
    checkpoint: &mut LoopCheckpoint,
    call: ExecCall,
) -> Result<(), HostError> {
    let request = CodeModeRunReq {
        session_id: checkpoint.session_id.clone(),
        code: call.code,
        language: call.language,
        backend: call.backend,
    };
    let result: CodeModeRunRes = call_json(host, services::CODEMODE, "run", &request).await?;
    machine::accept_exec(checkpoint, &call.call_id, &result);
    store::save(host, checkpoint).await?;
    let payload = json!({"call_id": call.call_id, "result": &result});
    store::append(host, &checkpoint.session_id, "tool_result", payload.clone()).await?;
    let _ = host.emit(topics::AGENT_TOOL_RESULT, payload).await;
    let _ = host
        .emit(topics::AGENT_STEP, step_payload(checkpoint))
        .await;
    Ok(())
}

fn step_payload(checkpoint: &LoopCheckpoint) -> Value {
    json!({
        "session_id": &checkpoint.session_id,
        "turn_id": checkpoint.turn_id,
        "step": checkpoint.step,
        "phase": &checkpoint.phase
    })
}

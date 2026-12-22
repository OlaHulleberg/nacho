use nacho_contracts::agent::{
    ExternalTurnReq, ExternalTurnRes, LoopCheckpoint, PromptUsage, RunTurnReq, TurnRes,
};
use nacho_contracts::llm::ChatMessage;
use nacho_contracts::topics;
use serde_json::json;

use crate::driver::{cancelled, emit_thinking, emit_ui, on_failure};
use crate::host::{Host, HostError, call_json};
use crate::machine;
use crate::store::{self, ExternalReceipt};

pub(crate) struct ExternalRun<'a> {
    pub service: &'a str,
    pub request: &'a RunTurnReq,
    pub fresh: bool,
}

pub(crate) async fn run<H: Host>(
    host: &H,
    checkpoint: &mut LoopCheckpoint,
    params: ExternalRun<'_>,
) -> Result<TurnRes, HostError> {
    emit_thinking(host, checkpoint).await;
    store::clear_stream(host, &checkpoint.session_id).await;
    if store::is_cancelled(host, &checkpoint.session_id).await {
        cancelled(host, checkpoint).await?;
        return Ok(machine::turn_response(checkpoint, 0));
    }
    let request = params.request;
    let (prompt, images) = if checkpoint.supports_vision == Some(false) {
        let prompt = crate::hooks::text_without_images(&request.prompt, request.images.len());
        (prompt, Vec::new())
    } else {
        (request.prompt.clone(), request.images.clone())
    };
    let ext_req = ExternalTurnReq {
        session_id: checkpoint.session_id.clone(),
        turn_id: checkpoint.turn_id,
        prompt,
        images,
        system_prompt: if params.fresh {
            system_prompt(checkpoint)
        } else {
            None
        },
        fresh: params.fresh,
        model_config: checkpoint.model_config.clone(),
    };
    let result =
        call_json::<_, _, ExternalTurnRes>(host, params.service, "run_external_turn", &ext_req)
            .await;
    finish(host, checkpoint, params.service, result, 1).await
}

pub(crate) async fn resume<H: Host>(
    host: &H,
    checkpoint: &mut LoopCheckpoint,
    service: &str,
) -> Result<TurnRes, HostError> {
    let req = ExternalTurnReq {
        session_id: checkpoint.session_id.clone(),
        turn_id: checkpoint.turn_id,
        prompt: String::new(),
        images: Vec::new(),
        system_prompt: None,
        fresh: false,
        model_config: checkpoint.model_config.clone(),
    };
    let result = call_json(host, service, "resume_external_turn", &req).await;
    let result = result.map_err(|err| {
        if matches!(
            err.code.as_str(),
            "unknown" | "unknown_method" | "service_not_found"
        ) {
            HostError::new(
                "external_turn_interrupted",
                "external turn interrupted and cannot be resumed",
            )
        } else {
            err
        }
    });
    finish(host, checkpoint, service, result, 0).await
}

async fn finish<H: Host>(
    host: &H,
    checkpoint: &mut LoopCheckpoint,
    service: &str,
    result: Result<ExternalTurnRes, HostError>,
    steps: u32,
) -> Result<TurnRes, HostError> {
    if store::is_cancelled(host, &checkpoint.session_id).await {
        store::save_external_receipt(
            host,
            &checkpoint.session_id,
            &ExternalReceipt {
                service: service.to_owned(),
                turn_id: checkpoint.turn_id,
            },
        )
        .await;
        cancelled(host, checkpoint).await?;
        return Ok(machine::turn_response(checkpoint, steps));
    }
    let previous = checkpoint.clone();
    checkpoint.step += steps;
    match result {
        Ok(res) => {
            if !complete(host, checkpoint, &previous, service, res).await? {
                return stale_response(host, checkpoint).await;
            }
        }
        Err(error) if error.code == "operation_superseded" => {
            return stale_response(host, checkpoint).await;
        }
        Err(error) => {
            machine::set_failed(checkpoint, &error.message);
            if !store::commit_external(host, &previous, checkpoint).await? {
                return stale_response(host, checkpoint).await;
            }
            on_failure(host, checkpoint, &error.message, Some(&error.code)).await?;
        }
    }
    Ok(machine::turn_response(checkpoint, steps))
}

async fn stale_response<H: Host>(
    host: &H,
    checkpoint: &LoopCheckpoint,
) -> Result<TurnRes, HostError> {
    let latest = store::load(host, &checkpoint.session_id)
        .await?
        .unwrap_or_else(|| checkpoint.clone());
    Ok(machine::turn_response(&latest, 0))
}

async fn complete<H: Host>(
    host: &H,
    checkpoint: &mut LoopCheckpoint,
    previous: &LoopCheckpoint,
    service: &str,
    res: ExternalTurnRes,
) -> Result<bool, HostError> {
    let answer = res.answer;
    let has_answer = !answer.trim().is_empty();
    if has_answer {
        checkpoint.messages.push(ChatMessage {
            role: "assistant".to_owned(),
            content: answer.clone(),
            images: Vec::new(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        });
    }
    if let Some(prompt_tokens) = res.prompt_tokens.filter(|&tokens| tokens > 0) {
        checkpoint.prompt_usage = Some(PromptUsage {
            prompt_tokens,
            message_count: crate::compact::count(&checkpoint.messages),
        });
    }
    if let Some(window) = res.context_window.filter(|&window| window > 0) {
        checkpoint.context_window = Some(window);
    }
    machine::set_completed(checkpoint, &answer);
    if !store::commit_external(host, previous, checkpoint).await? {
        return Ok(false);
    }
    store::save_external_receipt(
        host,
        &checkpoint.session_id,
        &ExternalReceipt {
            service: service.to_owned(),
            turn_id: checkpoint.turn_id,
        },
    )
    .await;
    if has_answer {
        let event = json!({ "role": "assistant", "content": &answer });
        store::append(host, &checkpoint.session_id, "assistant_message", event).await?;
    }
    if res.prompt_tokens.is_some() || res.context_window.is_some() {
        store::append_context(host, checkpoint).await;
    }
    let payload = json!({
        "session_id": &checkpoint.session_id,
        "turn_id": checkpoint.turn_id,
        "answer": answer
    });
    let _ = host.emit(topics::AGENT_DONE, payload).await;
    emit_ui(host, checkpoint).await;
    Ok(true)
}

fn system_prompt(checkpoint: &LoopCheckpoint) -> Option<String> {
    checkpoint
        .messages
        .first()
        .filter(|message| message.role == "system" && !message.content.trim().is_empty())
        .map(|message| message.content.clone())
}

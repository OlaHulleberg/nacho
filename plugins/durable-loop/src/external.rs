use nacho_contracts::agent::{
    ExternalTurnReq, ExternalTurnRes, LoopCheckpoint, PromptUsage, RunTurnReq, TurnRes,
};
use nacho_contracts::llm::ChatMessage;
use nacho_contracts::services;
use nacho_contracts::timer::{CancelTimerReq, ScheduleTimerReq};
use nacho_contracts::topics;
use serde_json::json;

use crate::driver::{cancelled, emit_thinking, emit_ui, on_failure};
use crate::host::{Host, HostError, call_json, encode};
use crate::machine;
use crate::store::{self, ExternalReceipt, ExternalRecoveryState};

pub(crate) const MAX_RECOVERY_ATTEMPTS: u32 = 4;
const RECOVERY_DELAYS_MS: [u64; 4] = [15_000, 45_000, 120_000, 240_000];
const MAX_CONTINUATION_PROMPT_CHARS: usize = 2_000;

pub(crate) struct ExternalRun<'a> {
    pub service: &'a str,
    pub request: &'a RunTurnReq,
    pub fresh: bool,
}

pub(crate) fn recovery_timer_id(session_id: &str) -> String {
    format!("external-recovery:{session_id}")
}

pub(crate) async fn cancel_recovery<H: Host>(host: &H, session_id: &str) {
    store::clear_external_recovery(host, session_id).await;
    let cancel = CancelTimerReq {
        timer_id: recovery_timer_id(session_id),
    };
    if let Ok(payload) = encode(&cancel) {
        let _ = host.call(services::TIMER, "cancel", payload).await;
    }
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
    let (mut prompt, images) = if checkpoint.supports_vision == Some(false) {
        let prompt = crate::hooks::text_without_images(&request.prompt, request.images.len());
        (prompt, Vec::new())
    } else {
        (request.prompt.clone(), request.images.clone())
    };
    crate::hooks::append_model_notices(host, &checkpoint.session_id, &mut prompt).await;
    let ext_req = ExternalTurnReq {
        session_id: checkpoint.session_id.clone(),
        turn_id: checkpoint.turn_id,
        prompt,
        audio: request.audio.clone(),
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
    finish(
        host,
        checkpoint,
        ExternalFinish {
            service: params.service,
            steps: 1,
            allow_recovery: true,
        },
        result,
    )
    .await
}

pub(crate) async fn resume<H: Host>(
    host: &H,
    checkpoint: &mut LoopCheckpoint,
    service: &str,
) -> Result<TurnRes, HostError> {
    let mut prompt = if store::paused(host, &checkpoint.session_id).await {
        store::clear_pause(host, &checkpoint.session_id).await?;
        "Your turn was briefly paused for a runtime update. All completed tool calls and workspace changes were preserved. Continue directly from where you left off without repeating completed work.".to_owned()
    } else {
        continuation_prompt(checkpoint)
    };
    store::resume_external(host, &checkpoint.session_id).await?;
    crate::hooks::append_model_notices(host, &checkpoint.session_id, &mut prompt).await;
    let req = ExternalTurnReq {
        session_id: checkpoint.session_id.clone(),
        turn_id: checkpoint.turn_id,
        prompt,
        audio: Vec::new(),
        images: Vec::new(),
        system_prompt: None,
        fresh: false,
        model_config: checkpoint.model_config.clone(),
    };
    let raw = call_json(host, service, "resume_external_turn", &req).await;
    let mut allow_recovery = true;
    let result = raw.map_err(|err| {
        if matches!(
            err.code.as_str(),
            "unknown" | "unknown_method" | "service_not_found"
        ) {
            allow_recovery = false;
            HostError::new(
                "external_turn_interrupted",
                "external turn interrupted and cannot be resumed",
            )
        } else {
            err
        }
    });
    finish(
        host,
        checkpoint,
        ExternalFinish {
            service,
            steps: 0,
            allow_recovery,
        },
        result,
    )
    .await
}

struct ExternalFinish<'a> {
    service: &'a str,
    steps: u32,
    allow_recovery: bool,
}

async fn finish_cancelled<H: Host>(
    host: &H,
    checkpoint: &mut LoopCheckpoint,
    service: &str,
) -> Result<(), HostError> {
    cancel_recovery(host, &checkpoint.session_id).await;
    store::save_external_receipt(
        host,
        &checkpoint.session_id,
        &ExternalReceipt {
            service: service.to_owned(),
            turn_id: checkpoint.turn_id,
        },
    )
    .await;
    cancelled(host, checkpoint).await
}

async fn defer_failure<H: Host>(
    host: &H,
    checkpoint: &LoopCheckpoint,
    ctx: &ExternalFinish<'_>,
    error: &HostError,
) -> bool {
    ctx.allow_recovery
        && is_recoverable_external_error(error)
        && try_schedule_recovery(host, checkpoint, error).await
}

async fn finish<H: Host>(
    host: &H,
    checkpoint: &mut LoopCheckpoint,
    ctx: ExternalFinish<'_>,
    result: Result<ExternalTurnRes, HostError>,
) -> Result<TurnRes, HostError> {
    if store::is_cancelled(host, &checkpoint.session_id).await
        && !result
            .as_ref()
            .is_ok_and(|r| r.stop.as_ref().is_some_and(|s| s.reason == "cancelled"))
    {
        finish_cancelled(host, checkpoint, ctx.service).await?;
        return Ok(machine::turn_response(checkpoint, ctx.steps));
    }
    if result.as_ref().is_ok_and(|res| {
        res.stop
            .as_ref()
            .is_some_and(|s| s.reason == "paused_for_update")
    }) {
        cancel_recovery(host, &checkpoint.session_id).await;
        store::mark_paused(host, checkpoint).await?;
        return Ok(machine::turn_response(checkpoint, ctx.steps));
    }
    finalize_result(host, checkpoint, ctx, result).await
}

async fn finalize_result<H: Host>(
    host: &H,
    checkpoint: &mut LoopCheckpoint,
    ctx: ExternalFinish<'_>,
    result: Result<ExternalTurnRes, HostError>,
) -> Result<TurnRes, HostError> {
    let previous = checkpoint.clone();
    checkpoint.step += ctx.steps;
    match result {
        Ok(res) => {
            crate::followups::steering::finish(host, checkpoint).await?;
            cancel_recovery(host, &checkpoint.session_id).await;
            if !complete(host, checkpoint, &previous, ctx.service, res).await? {
                return stale_response(host, checkpoint).await;
            }
        }
        Err(error) if error.code == "operation_superseded" => {
            return stale_response(host, checkpoint).await;
        }
        Err(error) => {
            if defer_failure(host, checkpoint, &ctx, &error).await {
                return Ok(machine::turn_response(checkpoint, ctx.steps));
            }
            crate::followups::steering::finish(host, checkpoint).await?;
            cancel_recovery(host, &checkpoint.session_id).await;
            machine::set_failed(checkpoint, &error.message);
            if !store::commit_external(host, &previous, checkpoint).await? {
                return stale_response(host, checkpoint).await;
            }
            on_failure(host, checkpoint, &error.message, Some(&error.code)).await?;
        }
    }
    Ok(machine::turn_response(checkpoint, ctx.steps))
}

pub(crate) fn is_recoverable_external_error(error: &HostError) -> bool {
    if matches!(
        error.code.as_str(),
        "cancelled"
            | "turn_aborted"
            | "acp_remote_turn"
            | "acp_harness"
            | "operation_superseded"
            | "sandbox_unconfigured"
            | "sandbox_quota_exhausted"
    ) {
        return false;
    }
    if matches!(
        error.code.as_str(),
        "http_timeout"
            | "http"
            | "network"
            | "network_error"
            | "transport"
            | "acp_host_interrupted"
            | "sandbox_unavailable"
            | "sandbox_rate_limited"
    ) || error.code.ends_with("_ready_timeout")
        || error.code.ends_with("_unresponsive")
        || error.code.ends_with("_not_ready")
        || error.code.ends_with("_stopping")
        || error.code.ends_with("_unavailable")
    {
        return true;
    }
    if error.code == "acp_proxy_http"
        && [
            "HTTP 429", "HTTP 502", "HTTP 503", "HTTP 504", "HTTP 520", "HTTP 522", "HTTP 524",
        ]
        .iter()
        .any(|needle| error.message.contains(needle))
    {
        return true;
    }
    let lower = error.message.to_ascii_lowercase();
    [
        "sse stream stalled",
        "did not finish stopping",
        "proxy operation interrupted",
        "connection reset",
        "temporarily unavailable",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn recovery_delay_ms(session_id: &str, attempt_index: u32) -> u64 {
    let base = RECOVERY_DELAYS_MS
        .get(attempt_index as usize)
        .copied()
        .unwrap_or(240_000);
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in session_id.bytes().chain(attempt_index.to_le_bytes()) {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    let jitter_pct = hash % 16;
    base.saturating_add(base.saturating_mul(jitter_pct) / 100)
}

async fn try_schedule_recovery<H: Host>(
    host: &H,
    checkpoint: &LoopCheckpoint,
    error: &HostError,
) -> bool {
    let existing = store::external_recovery(host, &checkpoint.session_id)
        .await
        .filter(|state| state.turn_id == checkpoint.turn_id);
    let attempts = existing.map_or(0, |state| state.attempts);
    if attempts >= MAX_RECOVERY_ATTEMPTS {
        return false;
    }
    let next_attempt = attempts + 1;
    let delay_ms = recovery_delay_ms(&checkpoint.session_id, attempts);
    if !schedule(host, &checkpoint.session_id, delay_ms).await {
        return false;
    }
    let state = ExternalRecoveryState {
        turn_id: checkpoint.turn_id,
        attempts: next_attempt,
        last_error_code: error.code.clone(),
        last_error_message: error.message.clone(),
    };
    store::save_external_recovery(host, &checkpoint.session_id, &state).await;
    let detail = format!(
        "Reconnecting to agent (retry {next_attempt}/{MAX_RECOVERY_ATTEMPTS})..."
    );
    store::mark_external_recovering(host, &checkpoint.session_id, next_attempt, &detail).await;
    emit_ui(host, checkpoint).await;
    true
}

fn continuation_prompt(checkpoint: &LoopCheckpoint) -> String {
    let original = checkpoint
        .messages
        .iter()
        .rev()
        .find(|message| message.role == "user" && !message.content.trim().is_empty())
        .map(|message| message.content.trim())
        .unwrap_or_default();
    if original.is_empty() {
        return String::new();
    }
    let excerpt: String = original.chars().take(MAX_CONTINUATION_PROMPT_CHARS).collect();
    format!(
        "Your previous turn was interrupted by a host restart. Inspect the current workspace state and continue finishing the original request without redoing completed work:\n\n{excerpt}"
    )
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
            audio: Vec::new(),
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
    checkpoint.stop = res.stop;
    match checkpoint.stop.clone() {
        Some(stop) if stop.reason == "cancelled" => machine::set_completed(checkpoint, "Stopped."),
        Some(stop) => machine::set_failed(checkpoint, &stop.message),
        None => machine::set_completed(checkpoint, &answer),
    }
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
        let mut event =
            json!({ "turn_id":checkpoint.turn_id,"role": "assistant", "content": &answer });
        if checkpoint.stop.is_some() {
            event["stop"] = json!(&checkpoint.stop);
        }
        store::append(host, &checkpoint.session_id, "assistant_message", event).await?;
    }
    if res.prompt_tokens.is_some() || res.context_window.is_some() {
        store::append_context(host, checkpoint).await;
    }
    emit_completion(host, checkpoint, &answer).await?;
    Ok(true)
}

async fn emit_completion<H: Host>(
    host: &H,
    checkpoint: &LoopCheckpoint,
    answer: &str,
) -> Result<(), HostError> {
    if let Some(stop) = &checkpoint.stop {
        if stop.reason == "cancelled" {
            return crate::driver::emit_cancelled(host, checkpoint).await;
        }
        return on_failure(host, checkpoint, &stop.message, Some(&stop.reason)).await;
    }
    let payload = json!({
        "session_id": &checkpoint.session_id,
        "turn_id": checkpoint.turn_id,
        "answer": answer
    });
    let _ = host.emit(topics::AGENT_DONE, payload).await;
    emit_ui(host, checkpoint).await;
    Ok(())
}

fn system_prompt(checkpoint: &LoopCheckpoint) -> Option<String> {
    checkpoint
        .messages
        .first()
        .filter(|message| message.role == "system" && !message.content.trim().is_empty())
        .map(|message| message.content.clone())
}

async fn schedule(host: &impl Host, session: &str, delay_ms: u64) -> bool {
    let req = ScheduleTimerReq {
        timer_id: Some(recovery_timer_id(session)),
        delay_ms,
        topic: crate::api::EXTERNAL_RECOVERY_TOPIC.into(),
        payload: json!({"session_id":session}),
        owner_plugin_id: crate::manifest::ID.into(),
    };
    let Ok(payload) = encode(&req) else {
        return false;
    };
    host.call(services::TIMER, "schedule", payload)
        .await
        .is_ok()
}

pub(crate) async fn rearm(host: &impl Host, session: &str) -> bool {
    let Some(state) = store::external_recovery(host, session).await else {
        return false;
    };
    if let Ok(Some(cp)) = store::load(host, session).await
        && cp.turn_id == state.turn_id
        && matches!(
            cp.phase,
            nacho_contracts::agent::LoopPhase::PendingExternal { .. }
        )
        && schedule(host, session, 1000).await
    {
        let detail = format!(
            "Reconnecting to agent (retry {}/{MAX_RECOVERY_ATTEMPTS})...",
            state.attempts
        );
        store::mark_external_recovering(host, session, state.attempts, &detail).await;
        return true;
    }
    store::clear_external_recovery(host, session).await;
    false
}

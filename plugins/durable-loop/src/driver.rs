use nacho_contracts::agent::{
    FollowUpItem, LoopCheckpoint, LoopPhase, PreModelContinuation, PromptUsage, ResumeReq,
    RunTurnReq, TurnRes,
};
use nacho_contracts::exec::{CodeModeRunReq, CodeModeRunRes};
use nacho_contracts::llm::{CompleteReq, CompleteRes, ImageAttachment, ToolDef};
use nacho_contracts::timer::ScheduleTimerReq;
use nacho_contracts::tools::{
    InvokeToolReq, InvokeToolRes, ListToolsRes, ResolvePendingToolReq, ToolInvocation,
};
use nacho_contracts::usage::UsageRecord;
use nacho_contracts::{services, topics};
use serde_json::{Value, json};

use crate::attachments;
use crate::compact;
use crate::external;
use crate::hooks::{self, TurnAdmission};
use crate::host::{Host, HostError, call_json, call_void};
use crate::machine::{self, Advance, ExecCall};
use crate::store;

const CODE_EXEC: &str = "code_exec";
const MOCK_PROVIDER: &str = "mock";

pub(crate) async fn run_turn<H: Host>(
    host: &H,
    request: RunTurnReq,
) -> Result<TurnRes, HostError> {
    let session_id = request.session_id.clone();
    store::require_local(host, &session_id).await?;
    external::cancel_recovery(host, &session_id).await;
    let previous = store::load(host, &session_id).await?;
    store::start_turn(host, &session_id).await;
    let response = run_started_turn(host, request, previous, None).await?;
    drain_follow_ups(host, &session_id, response).await
}

async fn drain_follow_ups<H: Host>(
    host: &H,
    session_id: &str,
    mut response: TurnRes,
) -> Result<TurnRes, HostError> {
    while machine::terminal(&response.phase) {
        let Some(next) = run_next(host, session_id, true).await? else {
            break;
        };
        response = next;
    }
    Ok(response)
}

pub(crate) async fn run_followups<H: Host>(
    host: &H,
    session_id: &str,
) -> Result<Option<TurnRes>, HostError> {
    store::require_local(host, session_id).await?;
    if store::status(host, session_id).await?.running || store::paused(host, session_id).await {
        return Ok(None);
    }
    let Some(response) = run_next(host, session_id, false).await? else {
        return Ok(None);
    };
    Ok(Some(drain_follow_ups(host, session_id, response).await?))
}

async fn run_next(
    host: &impl Host,
    session_id: &str,
    include_steers: bool,
) -> Result<Option<TurnRes>, HostError> {
    #[cfg(not(target_arch = "wasm32"))]
    let guard = crate::followups::session_lock(session_id)
        .lock_owned()
        .await;
    let (previous, pending, content, images, audio, attachments, automation) =
        if let Some((item, checkpoint)) = crate::followups::take_next(host, session_id).await? {
            let pending = Some(item.clone());
            (
                checkpoint,
                pending,
                item.content,
                item.images,
                item.audio,
                item.attachments,
                None,
            )
        } else if include_steers {
            let Some(message) = store::take_next_steer(host, session_id).await? else {
                return Ok(None);
            };
            let Some(checkpoint) = store::load(host, session_id).await? else {
                return Ok(None);
            };
            (
                checkpoint,
                None,
                message.content,
                message.images,
                message.audio,
                message.attachments,
                message.automation,
            )
        } else {
            return Ok(None);
        };
    let request = RunTurnReq {
        channel_notice: None,
        queue_if_busy: false,
        automation,
        agent: None,
        session_id: session_id.to_owned(),
        prompt: content,
        audio,
        images,
        attachments,
        model_config: previous.model_config.clone(),
        max_steps: previous.max_steps,
        step_budget: None,
        supports_audio: previous.supports_audio,
        supports_vision: previous.supports_vision,
        context_window: previous.context_window,
    };
    store::start_turn(host, session_id).await;
    #[cfg(not(target_arch = "wasm32"))]
    drop(guard);
    run_started_turn(host, request, Some(previous), pending)
        .await
        .map(Some)
}

async fn run_started_turn(
    host: &impl Host,
    request: RunTurnReq,
    previous: Option<LoopCheckpoint>,
    mut pending: Option<FollowUpItem>,
) -> Result<TurnRes, HostError> {
    let session_id = request.session_id.clone();
    let result = admit_turn(host, request, previous, &mut pending).await;
    store::finish_turn(host, &session_id).await;
    if let Some(item) = pending {
        crate::followups::restore(host, &session_id, item).await?;
    }
    result
}

async fn admit_turn(
    host: &impl Host,
    mut request: RunTurnReq,
    previous: Option<LoopCheckpoint>,
    pending: &mut Option<FollowUpItem>,
) -> Result<TurnRes, HostError> {
    let turn_id = machine::next_turn_id(previous.as_ref());
    let external_service = match hooks::emit_pre_turn(host, &request, turn_id).await? {
        TurnAdmission::Admit {
            model_config,
            external_service,
        } => {
            request.model_config = model_config;
            external_service
        }
        TurnAdmission::Deny(reason) => {
            return deny_turn(host, previous, &request, reason, pending).await;
        }
    };
    start_admitted_turn(host, request, previous, external_service, pending).await
}

async fn start_admitted_turn(
    host: &impl Host,
    mut request: RunTurnReq,
    previous: Option<LoopCheckpoint>,
    external_service: Option<String>,
    pending: &mut Option<FollowUpItem>,
) -> Result<TurnRes, HostError> {
    if !request.audio.is_empty() && request.supports_audio == Some(false) {
        return Err(HostError::new("unsupported_audio", "This model cannot accept audio."));
    }
    if external_service.is_some() && request.step_budget == Some(0) {
        return Err(HostError::new(
            "unsupported_step_budget",
            "external turns require a nonzero step budget",
        ));
    }
    crate::credentials::resolve(host, &mut request.model_config).await;
    let fresh = previous
        .as_ref()
        .is_none_or(|checkpoint| checkpoint.messages.is_empty());
    let external_fresh = match external_service.as_deref() {
        Some(service) => external_is_fresh(host, previous.as_ref(), &request, service, fresh).await,
        None => false,
    };
    let is_external = external_service.is_some();
    if let Some(cp) = previous.as_ref()
        && matches!(cp.phase, LoopPhase::PendingApproval { .. })
    {
        let payload = json!({ "session_id": &request.session_id, "turn_id": cp.turn_id });
        let _ = host.emit(topics::AGENT_CANCEL_REQUESTED, payload).await;
    }
    let suffix = attachments::resolve(
        host,
        &request.session_id,
        &request.attachments,
        request.supports_vision.unwrap_or(true),
        &mut request.images,
    )
    .await?;
    let original_prompt = request.prompt;
    request.prompt = attachments::append_attachment_suffix(&original_prompt, &suffix);
    let mut checkpoint = machine::new_turn(previous, &request);
    if let Some(service) = external_service {
        checkpoint.phase = LoopPhase::PendingExternal { service };
    }
    if fresh && checkpoint.model_config.provider != MOCK_PROVIDER {
        hooks::inject_system_prompt(host, &mut checkpoint).await?;
    }
    store::save(host, &checkpoint).await?;
    *pending = None;
    if is_external {
        store::resume_external(host, &checkpoint.session_id).await?;
    }
    run_admitted_turn(host, checkpoint, &request, external_fresh, &original_prompt).await
}

async fn external_is_fresh<H: Host>(
    host: &H,
    previous: Option<&LoopCheckpoint>,
    request: &RunTurnReq,
    service: &str,
    fresh: bool,
) -> bool {
    if fresh {
        return true;
    }
    let Some(prev) = previous else {
        return true;
    };
    if !matches!(prev.phase, LoopPhase::Completed { .. })
        || prev.model_config.provider != request.model_config.provider
        || prev.model_config.model != request.model_config.model
        || prev.model_config.account_id != request.model_config.account_id
    {
        return true;
    }
    store::external_receipt(host, &request.session_id)
        .await
        .is_none_or(|receipt| receipt.service != service || receipt.turn_id != prev.turn_id)
}

async fn run_admitted_turn<H: Host>(
    host: &H,
    checkpoint: LoopCheckpoint,
    request: &RunTurnReq,
    external_fresh: bool,
    original_prompt: &str,
) -> Result<TurnRes, HostError> {
    append_user_turn(host, request, original_prompt).await?;
    emit_ui(host, &checkpoint).await;
    execute_turn(host, checkpoint, request, external_fresh).await
}

async fn execute_turn<H: Host>(
    host: &H,
    mut checkpoint: LoopCheckpoint,
    request: &RunTurnReq,
    fresh: bool,
) -> Result<TurnRes, HostError> {
    if let LoopPhase::PendingExternal { service } = checkpoint.phase.clone() {
        return external::run(
            host,
            &mut checkpoint,
            external::ExternalRun {
                service: &service,
                request,
                fresh,
            },
        )
        .await;
    }
    drive(host, checkpoint, request.step_budget).await
}

async fn deny_turn<H: Host>(
    host: &H,
    previous: Option<LoopCheckpoint>,
    request: &RunTurnReq,
    reason: String,
    pending: &mut Option<FollowUpItem>,
) -> Result<TurnRes, HostError> {
    let turn_id = machine::next_turn_id(previous.as_ref());
    let checkpoint = machine::denied_turn(previous, &request.session_id, turn_id, &reason);
    store::save(host, &checkpoint).await?;
    *pending = None;
    append_user_turn(host, request, &request.prompt).await?;
    on_failure(host, &checkpoint, &reason, Some("turn_aborted")).await?;
    Ok(machine::turn_response(&checkpoint, 0))
}

async fn append_user_turn<H: Host>(
    host: &H,
    request: &RunTurnReq,
    prompt: &str,
) -> Result<(), HostError> {
    let mut payload = attachments::user_payload(prompt, &request.images, &request.audio, &request.attachments);
    if let Some(notice)=&request.channel_notice{payload["channel_notice"]=json!(notice);}
    if let Some(source) = &request.automation {
        payload["automation"] = json!(source);
    } else if let Some(source) = &request.agent {
        payload["agent"] = json!(source);
    }
    if !request.model_config.model.trim().is_empty() {
        payload["model"] = json!({
            "provider": request.model_config.provider,
            "model": request.model_config.model,
            "reasoning_effort": request.model_config.reasoning_effort,
            "reasoning_effort_value": request.model_config.reasoning_effort_value,
        });
    }
    store::append(host, &request.session_id, "user_message", payload).await
}

pub(crate) async fn resume<H: Host>(host: &H, request: ResumeReq) -> Result<TurnRes, HostError> {
    let session_id = request.session_id.clone();
    let response = resume_once(host, request).await?;
    drain_follow_ups(host, &session_id, response).await
}

async fn resume_once<H: Host>(host: &H, request: ResumeReq) -> Result<TurnRes, HostError> {
    store::require_local(host, &request.session_id).await?;
    let mut checkpoint = store::load(host, &request.session_id)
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
    crate::credentials::resolve(host, &mut checkpoint.model_config).await;
    if let LoopPhase::PendingExternal { service } = checkpoint.phase.clone() {
        if store::is_actively_running(host, &request.session_id).await? {
            return Err(compact::busy(&request.session_id));
        }
        let result = external::resume(host, &mut checkpoint, &service).await;
        store::finish_turn(host, &request.session_id).await;
        return result;
    }
    if store::paused(host, &checkpoint.session_id).await {
        store::clear_pause(host, &checkpoint.session_id).await?;
    }
    store::resume_turn(host, &checkpoint.session_id, checkpoint.step).await;
    emit_ui(host, &checkpoint).await;
    let result = drive(host, checkpoint, request.step_budget).await;
    store::finish_turn(host, &request.session_id).await;
    result
}

pub(crate) async fn request_cancel(host: &impl Host, session_id: &str) -> Result<(), HostError> {
    let recovering = store::is_recovering(host, session_id).await;
    external::cancel_recovery(host, session_id).await;
    store::cancel(host, session_id).await?;
    store::clear_pause(host, session_id).await?;
    let paused = store::paused(host, session_id).await;
    let checkpoint = store::load(host, session_id).await?;
    let turn_id = checkpoint.as_ref().map_or(0, |cp| cp.turn_id);
    if let Some(mut checkpoint) = checkpoint
        && (paused
            || matches!(checkpoint.phase, LoopPhase::PendingApproval { .. })
            || (recovering && matches!(checkpoint.phase, LoopPhase::PendingExternal { .. })))
    {
        cancelled(host, &mut checkpoint).await?;
        store::finish_turn_force(host, session_id).await;
    }
    let payload = json!({ "session_id": session_id, "turn_id": turn_id });
    let _ = host.emit(topics::AGENT_CANCEL_REQUESTED, payload).await;
    Ok(())
}

async fn drive<H: Host>(
    host: &H,
    mut checkpoint: LoopCheckpoint,
    budget: Option<u32>,
) -> Result<TurnRes, HostError> {
    let mut steps = 0;
    let mut compact_failed = false;
    while !machine::terminal(&checkpoint.phase) {
        if store::is_cancelled(host, &checkpoint.session_id).await {
            cancelled(host, &mut checkpoint).await?;
            break;
        }
        if store::is_pause_requested(host, &checkpoint.session_id).await? {
            store::mark_paused(host, &checkpoint).await?;
            break;
        }
        if steps > 0 {
            store::touch(host, &checkpoint).await;
            emit_ui(host, &checkpoint).await;
        }
        if !within_budget(budget, steps)
            || !step_once(host, &mut checkpoint, &mut compact_failed).await?
        {
            break;
        }
        steps += 1;
    }
    Ok(machine::turn_response(&checkpoint, steps))
}

fn within_budget(budget: Option<u32>, steps: u32) -> bool {
    budget.is_none_or(|limit| steps < limit)
}

async fn step_once<H: Host>(
    host: &H,
    checkpoint: &mut LoopCheckpoint,
    compact_failed: &mut bool,
) -> Result<bool, HostError> {
    match checkpoint.phase.clone() {
        LoopPhase::PendingModel => model_step(host, checkpoint, compact_failed).await?,
        LoopPhase::PendingExec { call_id, .. } => match pending_exec(checkpoint, &call_id) {
            Ok(call) => exec_step(host, checkpoint, call).await?,
            Err(error) => abandon_call(host, checkpoint, error).await?,
        },
        _ => return Ok(false),
    }
    Ok(true)
}

async fn abandon_call<H: Host>(
    host: &H,
    checkpoint: &mut LoopCheckpoint,
    error: HostError,
) -> Result<(), HostError> {
    machine::set_failed(checkpoint, &error.message);
    store::save(host, checkpoint).await?;
    on_failure(host, checkpoint, &error.message, None).await
}

fn pending_exec(checkpoint: &LoopCheckpoint, call_id: &str) -> Result<ExecCall, HostError> {
    let call = machine::pending_call(checkpoint, call_id).ok_or_else(|| {
        HostError::new(
            "missing_tool_call",
            format!("missing pending tool call {call_id}"),
        )
    })?;
    machine::exec_call(&call).map_err(|error| HostError::new("invalid_tool_call", error))
}

fn prompt_usage(request: &CompleteReq, response: &CompleteRes) -> Option<PromptUsage> {
    response.usage.as_ref().map(|usage| PromptUsage {
        prompt_tokens: usage.prompt_tokens,
        message_count: compact::count(&request.messages),
    })
}

async fn prepare_pre_model<H: Host>(
    host: &H,
    checkpoint: &mut LoopCheckpoint,
) -> Result<(), HostError> {
    if checkpoint.pre_model_step == Some(checkpoint.step) {
        return Ok(());
    }
    let pending = hooks::collect_pre_model(host, checkpoint).await?;
    if !pending.is_empty() {
        hooks::commit_pre_model(host, checkpoint, pending).await?;
        emit_ui(host, checkpoint).await;
    }
    Ok(())
}

async fn model_step<H: Host>(
    host: &H,
    checkpoint: &mut LoopCheckpoint,
    compact_failed: &mut bool,
) -> Result<(), HostError> {
    compact::compact_if_needed(host, checkpoint, compact_failed).await;
    prepare_pre_model(host, checkpoint).await?;
    store::set_detail(host, &checkpoint.session_id, checkpoint.step, "Thinking...").await;
    emit_thinking(host, checkpoint).await;
    store::clear_stream(host, &checkpoint.session_id).await;
    let request = CompleteReq {
        config: checkpoint.model_config.clone(),
        messages: hooks::messages_for_model(host, checkpoint).await,
        tools: tool_definitions(host, &checkpoint.session_id).await,
        stream_session_id: stream_session(checkpoint),
        headers: Default::default(),
    };
    if store::is_cancelled(host, &checkpoint.session_id).await {
        return cancelled(host, checkpoint).await;
    }
    let result = call_json::<_, _, CompleteRes>(host, services::LLM, "complete", &request).await;
    store::clear_stream(host, &checkpoint.session_id).await;
    match result {
        Ok(response) => finish_model_response(host, checkpoint, &request, response).await,
        Err(error) => recover_model_error(host, checkpoint, error).await,
    }
}

async fn finish_model_response<H: Host>(
    host: &H,
    checkpoint: &mut LoopCheckpoint,
    request: &CompleteReq,
    response: CompleteRes,
) -> Result<(), HostError> {
    emit_model_usage(host, checkpoint, &response).await;
    let usage = prompt_usage(request, &response);
    let advance = machine::accept_model(checkpoint, response);
    checkpoint.prompt_usage = usage.or(checkpoint.prompt_usage);
    persist_model(host, checkpoint, advance).await?;
    if usage.is_some() {
        store::append_context(host, checkpoint).await;
    }
    Ok(())
}

fn stream_session(checkpoint: &LoopCheckpoint) -> Option<String> {
    if checkpoint.model_config.provider == MOCK_PROVIDER {
        None
    } else {
        Some(checkpoint.session_id.clone())
    }
}

fn missing_service(e: &HostError, id: &str) -> bool {
    matches!(e.code.as_str(), "unknown_service" | "service_not_found")
        || e.message.contains(&format!("service '{id}' not found"))
}

async fn code_allowed(host: &impl Host, session: &str) -> bool {
    let req = json!({"session_id":session,"spec_id":"tools.code_exec"});
    match host.call(services::PERMISSIONS, "evaluate", req).await {
        Ok(v) => v["allowed"] == true,
        Err(e) if missing_service(&e, services::PERMISSIONS) => {
            let meta=host.call(services::SESSION,"get_session",json!({"id":session})).await;
            if !meta.is_ok_and(|m|m["session"]["zone_id"]=="root") {
                return false;
            }
            let key =
                json!({"namespace":nacho_contracts::permissions::ZONES_NAMESPACE,"key":session});
            host.call(services::STORAGE, "kv_get", key)
                .await
                .is_ok_and(|v| v.get("value").is_some_and(Value::is_null))
        }
        _ => false,
    }
}

async fn tool_definitions(host: &impl Host, session: &str) -> Vec<ToolDef> {
    match call_json::<_, _, ListToolsRes>(
        host,
        services::TOOLS,
        "list_defs",
        &json!({"session_id":session}),
    )
    .await
    {
        Ok(res) => return res.tools,
        Err(e) if missing_service(&e, services::TOOLS) && code_allowed(host, session).await => {}
        Err(_) => return vec![],
    }
    call_json::<_, _, ToolDef>(host, services::CODEMODE, "tool_def", &Value::Null)
        .await
        .map(|tool| vec![tool])
        .unwrap_or_default()
}

async fn persist_model<H: Host>(
    host: &H,
    checkpoint: &mut LoopCheckpoint,
    advance: Advance,
) -> Result<(), HostError> {
    if store::is_cancelled(host, &checkpoint.session_id).await {
        return stop_after_model(host, checkpoint, advance).await;
    }
    store::save(host, checkpoint).await?;
    match advance {
        Advance::Exec(Some(text)) => on_assistant_prelude(host, checkpoint, text).await,
        Advance::Exec(None) => Ok(()),
        Advance::Done(answer) => on_done(host, checkpoint, answer).await,
        Advance::Failed(error) => on_failure(host, checkpoint, &error, None).await,
    }
}

async fn stop_after_model<H: Host>(
    host: &H,
    checkpoint: &mut LoopCheckpoint,
    advance: Advance,
) -> Result<(), HostError> {
    if let Advance::Done(text) | Advance::Exec(Some(text)) = advance
        && !text.trim().is_empty()
    {
        on_assistant_prelude(host, checkpoint, text).await?;
    }
    cancelled(host, checkpoint).await
}

async fn on_assistant_prelude<H: Host>(
    host: &H,
    checkpoint: &LoopCheckpoint,
    content: String,
) -> Result<(), HostError> {
    let event = json!({"turn_id":checkpoint.turn_id,"role": "assistant", "content": &content});
    store::append(host, &checkpoint.session_id, "assistant_message", event).await?;
    emit_ui(host, checkpoint).await;
    Ok(())
}

async fn emit_tool_call<H: Host>(
    host: &H,
    checkpoint: &LoopCheckpoint,
    call: &ExecCall,
) -> Result<(), HostError> {
    let payload = json!({
        "call_id": &call.call_id,
        "name": &call.name,
        "arguments": &call.arguments,
        "code": &call.code,
        "language": &call.language,
        "backend": call.backend
    });
    store::append(host, &checkpoint.session_id, "tool_call", payload.clone()).await?;
    let _ = host.emit(topics::AGENT_TOOL_CALL, payload).await;
    let _ = host
        .emit(topics::AGENT_STEP, step_payload(checkpoint))
        .await;
    emit_ui(host, checkpoint).await;
    Ok(())
}

async fn on_done<H: Host>(
    host: &H,
    checkpoint: &mut LoopCheckpoint,
    answer: String,
) -> Result<(), HostError> {
    if !answer.trim().is_empty() {
        let event = json!({"turn_id":checkpoint.turn_id,"role": "assistant", "content": &answer});
        store::append(host, &checkpoint.session_id, "assistant_message", event).await?;
    }
    if !store::is_cancelled(host, &checkpoint.session_id).await
        && checkpoint.step < checkpoint.max_steps
        && checkpoint.pre_model_step != Some(checkpoint.step)
    {
        let pending = hooks::collect_pre_model(host, checkpoint).await?;
        let follow_up = pending.iter().any(|message| {
            message.visible || message.continuation == PreModelContinuation::FollowUp
        });
        if follow_up {
            checkpoint.phase = LoopPhase::PendingModel;
        }
        hooks::commit_pre_model(host, checkpoint, pending).await?;
        if follow_up {
            emit_ui(host, checkpoint).await;
            return Ok(());
        }
    }
    if answer.trim().is_empty() {
        let event = json!({
            "role": "system",
            "content": "Model finished without returning a response."
        });
        store::append(host, &checkpoint.session_id, "empty_response", event).await?;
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

pub(crate) async fn on_failure<H: Host>(
    host: &H,
    checkpoint: &LoopCheckpoint,
    error: &str,
    error_code: Option<&str>,
) -> Result<(), HostError> {
    crate::followups::steering::release(host, &checkpoint.session_id, checkpoint.turn_id).await?;
    let mut event = json!({"role": "system", "content": error});
    if let Some(stop) = &checkpoint.stop {
        event["stop"] = json!(stop);
        event["turn_id"] = json!(checkpoint.turn_id);
    }
    store::append(host, &checkpoint.session_id, "error", event).await?;
    let mut payload = json!({
        "session_id": &checkpoint.session_id,
        "turn_id": checkpoint.turn_id,
        "error": error
    });
    if let Some(stop) = &checkpoint.stop {
        payload["stop"] = json!(stop);
    }
    if let Some(code) = error_code.map(str::trim).filter(|code| !code.is_empty()) {
        payload["error_code"] = json!(code);
    }
    if let Some(id) = checkpoint
        .model_config
        .account_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    {
        payload["account_id"] = json!(id);
    }
    let _ = host.emit(topics::AGENT_DONE, payload).await;
    emit_ui(host, checkpoint).await;
    Ok(())
}

async fn exec_step<H: Host>(
    host: &H,
    checkpoint: &mut LoopCheckpoint,
    call: ExecCall,
) -> Result<(), HostError> {
    let detail = format!("Running {}...", call.name);
    store::set_detail(host, &checkpoint.session_id, checkpoint.step, &detail).await;
    emit_tool_call(host, checkpoint, &call).await?;
    let exposed = tools_expose(host, &checkpoint.session_id, &call.name).await;
    if store::is_cancelled(host, &checkpoint.session_id).await {
        return cancelled(host, checkpoint).await;
    }
    let (result, ok) = match execute_call(host, checkpoint, &call, exposed).await {
        Ok(value) => {
            let ok = value.get("ok").and_then(Value::as_bool).unwrap_or(true);
            (value, ok)
        }
        Err(error) => (failure_value(&error.message), false),
    };
    if store::is_cancelled(host, &checkpoint.session_id).await {
        return cancelled(host, checkpoint).await;
    }
    if let Some(pending) = result.get("pending").filter(|value| value.is_object()) {
        return suspend_for_approval(host, checkpoint, &call, pending).await;
    }
    record_tool_result(host, checkpoint, &call.call_id, result, ok).await
}

async fn suspend_for_approval<H: Host>(
    host: &H,
    checkpoint: &mut LoopCheckpoint,
    call: &ExecCall,
    pending: &Value,
) -> Result<(), HostError> {
    let request_id = pending
        .get("request_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let summary = pending
        .get("summary")
        .and_then(Value::as_str)
        .unwrap_or("Approval required")
        .to_owned();
    checkpoint.phase = LoopPhase::PendingApproval {
        call_id: call.call_id.clone(),
        request_id: request_id.clone(),
    };
    store::save(host, checkpoint).await?;
    let payload = json!({
        "call_id": &call.call_id,
        "name": &call.name,
        "request_id": request_id,
        "summary": summary
    });
    store::append(host, &checkpoint.session_id, "tool_pending", payload).await?;
    emit_ui(host, checkpoint).await;
    Ok(())
}

pub(crate) async fn resolve_pending_tool<H: Host>(
    host: &H,
    request: ResolvePendingToolReq,
) -> Result<TurnRes, HostError> {
    store::require_local(host, &request.session_id).await?;
    let mut checkpoint = store::load(host, &request.session_id)
        .await?
        .ok_or_else(|| {
            HostError::new(
                "no_checkpoint",
                format!("no checkpoint for session {}", request.session_id),
            )
        })?;
    let LoopPhase::PendingApproval { call_id, .. } = checkpoint.phase.clone() else {
        return Err(HostError::new(
            "no_pending_approval",
            "session is not waiting for tool approval",
        ));
    };
    if call_id != request.call_id {
        return Err(HostError::new(
            "pending_call_mismatch",
            "approval does not match the pending tool call",
        ));
    }
    let serialized = serde_json::to_string(&request.result)
        .map_err(|error| HostError::new("tool_encode", error.to_string()))?;
    let images = request.result.images.clone();
    let ok = request.result.ok;
    let next_phase = machine::accept_tool_result(&mut checkpoint, &call_id, &serialized, images);
    store::save(host, &checkpoint).await?;
    let payload = json!({
        "call_id": call_id,
        "ok": ok,
        "result": request.result
    });
    store::append(host, &checkpoint.session_id, "tool_result", payload.clone()).await?;
    let _ = host.emit(topics::AGENT_TOOL_RESULT, payload).await;
    if let LoopPhase::Failed { error } = next_phase {
        on_failure(host, &checkpoint, &error, None).await?;
        store::finish_turn(host, &checkpoint.session_id).await;
        return Ok(machine::turn_response(&checkpoint, 0));
    }
    store::resume_turn(host, &checkpoint.session_id, checkpoint.step).await;
    emit_ui(host, &checkpoint).await;
    if schedule_approval_resume(host, &checkpoint.session_id).await {
        return Ok(machine::turn_response(&checkpoint, 0));
    }
    let result = drive(host, checkpoint, None).await;
    store::finish_turn(host, &request.session_id).await;
    drain_follow_ups(host, &request.session_id, result?).await
}

async fn schedule_approval_resume<H: Host>(host: &H, session_id: &str) -> bool {
    let Ok(payload) = serde_json::to_value(ResumeReq {
        session_id: session_id.to_owned(),
        step_budget: None,
    }) else {
        return false;
    };
    let request = ScheduleTimerReq {
        timer_id: Some(format!("approval-resume:{session_id}")),
        delay_ms: 50,
        topic: crate::api::APPROVAL_RESUME_TOPIC.to_owned(),
        payload,
        owner_plugin_id: crate::manifest::ID.to_owned(),
    };
    call_void(host, services::TIMER, "schedule", &request)
        .await
        .is_ok()
}

async fn record_tool_result<H: Host>(
    host: &H,
    checkpoint: &mut LoopCheckpoint,
    call_id: &str,
    result: Value,
    ok: bool,
) -> Result<(), HostError> {
    let (serialized, images) = split_tool_result(&result);
    let next_phase = machine::accept_tool_result(checkpoint, call_id, &serialized, images);
    store::save(host, checkpoint).await?;
    let payload = json!({"call_id": call_id, "ok": ok, "result": result});
    store::append(host, &checkpoint.session_id, "tool_result", payload.clone()).await?;
    let _ = host.emit(topics::AGENT_TOOL_RESULT, payload).await;
    let _ = host
        .emit(topics::AGENT_STEP, step_payload(checkpoint))
        .await;
    if let LoopPhase::Failed { error } = next_phase {
        return on_failure(host, checkpoint, &error, None).await;
    }
    emit_ui(host, checkpoint).await;
    Ok(())
}

fn split_tool_result(result: &Value) -> (String, Vec<ImageAttachment>) {
    let Ok(mut response) = serde_json::from_value::<InvokeToolRes>(result.clone()) else {
        return (
            serde_json::to_string(result).unwrap_or_default(),
            Vec::new(),
        );
    };
    let images = std::mem::take(&mut response.images);
    (
        serde_json::to_string(&response).unwrap_or_default(),
        images,
    )
}

fn failure_value(message: &str) -> Value {
    json!({"ok": false, "summary": "tool failed", "output": message})
}

async fn execute_call<H: Host>(
    host: &H,
    checkpoint: &LoopCheckpoint,
    call: &ExecCall,
    exposed: Result<bool, HostError>,
) -> Result<Value, HostError> {
    if matches!(exposed, Ok(true)) {
        return invoke_tool(host, checkpoint, call).await;
    }
    if call.name == CODE_EXEC
        && exposed.is_err_and(|e| missing_service(&e, services::TOOLS))
        && code_allowed(host, &checkpoint.session_id).await
    {
        return run_code(host, checkpoint, call).await;
    }
    Err(HostError::new(
        "tool_unavailable",
        format!("tool {} is not available", call.name),
    ))
}

async fn tools_expose<H: Host>(host: &H, session: &str, name: &str) -> Result<bool, HostError> {
    call_json::<_, _, ListToolsRes>(
        host,
        services::TOOLS,
        "list_defs",
        &json!({"session_id":session}),
    )
    .await
    .map(|response| response.tools.iter().any(|tool| tool.name == name))
}

async fn invoke_tool<H: Host>(
    host: &H,
    checkpoint: &LoopCheckpoint,
    call: &ExecCall,
) -> Result<Value, HostError> {
    let request = InvokeToolReq {
        session_id: checkpoint.session_id.clone(),
        tool_name: call.name.clone(),
        arguments: call.arguments.clone(),
        invocation: Some(ToolInvocation {
            turn_id: Some(checkpoint.turn_id),
            call_id: Some(call.call_id.clone()),
            external: false,
        }),
    };
    let response: InvokeToolRes = call_json(host, services::TOOLS, "invoke", &request).await?;
    serde_json::to_value(&response)
        .map_err(|error| HostError::new("tool_encode", error.to_string()))
}

async fn run_code<H: Host>(
    host: &H,
    checkpoint: &LoopCheckpoint,
    call: &ExecCall,
) -> Result<Value, HostError> {
    let request = CodeModeRunReq {
        session_id: checkpoint.session_id.clone(),
        code: call.code.clone(),
        language: call.language.clone(),
        backend: call.backend,
        compute_tier: call.compute_tier,
        timeout_ms: None,
        logical_session_id: Some(checkpoint.session_id.clone()),
        invocation: Some(ToolInvocation {
            turn_id: Some(checkpoint.turn_id),
            call_id: Some(call.call_id.clone()),
            external: false,
        }),
    };
    let response: CodeModeRunRes = call_json(host, services::CODEMODE, "run", &request).await?;
    let ok = response.exit_code == 0;
    let mut value = serde_json::to_value(&response)
        .map_err(|error| HostError::new("exec_encode", error.to_string()))?;
    if let Value::Object(map) = &mut value {
        map.insert("ok".to_owned(), json!(ok));
    }
    Ok(value)
}

async fn recover_model_error<H: Host>(
    host: &H,
    checkpoint: &mut LoopCheckpoint,
    host_error: HostError,
) -> Result<(), HostError> {
    if store::is_cancelled(host, &checkpoint.session_id).await {
        return cancelled(host, checkpoint).await;
    }
    let error = format!("model error: {}", host_error.message);
    machine::set_failed(checkpoint, &error);
    store::save(host, checkpoint).await?;
    on_failure(host, checkpoint, &error, Some(&host_error.code)).await
}

pub(crate) async fn cancelled<H: Host>(
    host: &H,
    checkpoint: &mut LoopCheckpoint,
) -> Result<(), HostError> {
    let previous =
        matches!(checkpoint.phase, LoopPhase::PendingExternal { .. }).then(|| checkpoint.clone());
    crate::followups::steering::finish(host, checkpoint).await?;
    machine::set_completed(checkpoint, "Stopped.");
    checkpoint.stop = Some(nacho_contracts::agent::TurnStop {
        reason: "cancelled".into(),
        message: "Stopped.".into(),
        retryable: false,
    });
    if let Some(previous) = previous {
        if !store::commit_external(host, &previous, checkpoint).await? {
            return Ok(());
        }
    } else {
        store::save(host, checkpoint).await?;
    }
    emit_cancelled(host, checkpoint).await
}

pub(crate) async fn emit_cancelled<H: Host>(
    host: &H,
    checkpoint: &LoopCheckpoint,
) -> Result<(), HostError> {
    store::clear_stream(host, &checkpoint.session_id).await;
    store::clear_steer(host, &checkpoint.session_id).await;
    let payload = json!({
        "stop":&checkpoint.stop,
        "session_id": &checkpoint.session_id,
        "turn_id": checkpoint.turn_id,
        "answer": "Stopped."
    });
    store::append(host, &checkpoint.session_id, "cancelled", payload.clone()).await?;
    let _ = host.emit(topics::AGENT_CANCELLED, payload.clone()).await;
    let _ = host.emit(topics::AGENT_DONE, payload).await;
    emit_ui(host, checkpoint).await;
    Ok(())
}

pub(crate) async fn emit_thinking<H: Host>(host: &H, checkpoint: &LoopCheckpoint) {
    let payload = json!({
        "session_id": &checkpoint.session_id,
        "turn_id": checkpoint.turn_id,
        "step": checkpoint.step
    });
    let _ = host.emit(topics::AGENT_THINKING, payload).await;
}

pub(crate) async fn emit_ui<H: Host>(host: &H, checkpoint: &LoopCheckpoint) {
    let _ = host
        .emit(topics::UI_UPDATED, step_payload(checkpoint))
        .await;
}

async fn emit_model_usage<H: Host>(
    host: &H,
    checkpoint: &LoopCheckpoint,
    response: &CompleteRes,
) {
    let Some(usage) = response.usage.as_ref() else {
        return;
    };
    let record = UsageRecord {
        timestamp_ms: now_ms(),
        session_id: checkpoint.session_id.clone(),
        turn_id: checkpoint.turn_id,
        host_id: "local".to_owned(),
        provider_id: checkpoint.model_config.provider.clone(),
        provider_label: None,
        model: checkpoint.model_config.model.clone(),
        input_tokens: u64::from(usage.prompt_tokens),
        cached_input_tokens: u64::from(usage.cache_read),
        cache_write_tokens: u64::from(usage.cache_write),
        output_tokens: u64::from(usage.completion_tokens),
        reasoning_tokens: 0,
        reported_cost_usd: None,
    };
    if let Ok(payload) = serde_json::to_value(&record) {
        let _ = host.emit(topics::USAGE_RECORDED, payload).await;
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) fn now_ms() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|dur| u64::try_from(dur.as_millis()).ok())
        .unwrap_or(0)
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) fn now_ms() -> u64 {
    js_sys::Date::now().max(0.0) as u64
}

fn step_payload(checkpoint: &LoopCheckpoint) -> Value {
    json!({
        "session_id": &checkpoint.session_id,
        "turn_id": checkpoint.turn_id,
        "step": checkpoint.step,
        "phase": &checkpoint.phase
    })
}

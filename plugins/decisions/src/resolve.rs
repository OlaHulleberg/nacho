use std::collections::BTreeSet;

use nacho_contracts::decision::{
    CreateDecisionReq, DecisionAction, DecisionHandlerReq, DecisionHandlerRes, DecisionInput,
    DecisionKind, DecisionNextReq, DecisionRecord, DecisionResult, DecisionSelectReq,
    DecisionStatus, DecisionStep, DecisionStepAnswer, DecisionToolBinding, GetDecisionReq,
    GetDecisionRes, ListDecisionsReq, ListDecisionsRes,
};
use nacho_contracts::orchestration::{SendThreadReq, ThreadSendMode};
use nacho_contracts::services;
use nacho_contracts::tools::{InvokeToolRes, ResolvePendingToolReq};
use nacho_contracts::topics;
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_json, call_void, decode, encode};
use crate::projection;
use crate::store;
use crate::validate::validate_request;

pub(crate) fn now_ms() -> u64 {
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .and_then(|duration| u64::try_from(duration.as_millis()).ok())
            .unwrap_or(0)
    }
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        js_sys::Date::now().max(0.0) as u64
    }
}

fn new_id() -> Result<String, HostError> {
    let mut bytes = [0_u8; 8];
    getrandom::fill(&mut bytes).map_err(|error| HostError::new("random", error.to_string()))?;
    let mut id = String::from("dec_");
    for byte in bytes {
        id.push_str(&format!("{byte:02x}"));
    }
    Ok(id)
}

pub(crate) fn record_root(record: &DecisionRecord) -> String {
    let root = record.request.root_session_id.trim();
    if root.is_empty() {
        record.request.session_id.clone()
    } else {
        root.to_owned()
    }
}

pub(crate) async fn emit_updated<H: Host>(host: &H, root_session_id: &str) {
    let _ = host
        .emit(
            topics::UI_UPDATED,
            json!({"kind": "state", "plugin_id": crate::manifest::ID}),
        )
        .await;
    let _ = host
        .emit(
            topics::DECISIONS_UPDATED,
            json!({
                "plugin_id": crate::manifest::ID,
                "root_session_id": root_session_id
            }),
        )
        .await;
}

pub(crate) async fn emit_record_updated<H: Host>(host: &H, record: &DecisionRecord) {
    emit_updated(host, &record_root(record)).await;
}

pub(crate) async fn create_record<H: Host>(
    host: &H,
    request: CreateDecisionReq,
) -> Result<DecisionRecord, HostError> {
    validate_request(&request.request)?;
    let mut body = request.request;
    if body.root_session_id.trim().is_empty() {
        body.root_session_id = body.session_id.clone();
    }
    let now = now_ms();
    let expires_at_ms = body.ttl_ms.map(|ttl| now.saturating_add(ttl));
    let requested_id = request
        .id
        .map(|id| id.trim().to_owned())
        .filter(|id| !id.is_empty());
    let id = match requested_id {
        Some(id) => id,
        None => new_id()?,
    };
    let record = DecisionRecord {
        id: id.clone(),
        request: body,
        status: DecisionStatus::Pending,
        step: 0,
        answers: Vec::new(),
        result: None,
        created_at_ms: now,
        expires_at_ms,
    };
    let saved = store::compare_put(
        host,
        &store::record_key(&id),
        None,
        encode(&record)?,
    )
    .await?;
    if !saved {
        return Err(HostError::new(
            "decision_exists",
            "A decision with this id already exists.",
        ));
    }
    emit_record_updated(host, &record).await;
    Ok(record)
}

pub(crate) async fn list_records<H: Host>(
    host: &H,
    request: ListDecisionsReq,
) -> Result<ListDecisionsRes, HostError> {
    let now = now_ms();
    let items: Vec<(String, DecisionRecord)> = store::list_prefix(host, "request:").await?;
    let mut decisions: Vec<DecisionRecord> = items
        .into_iter()
        .map(|(_, record)| record)
        .filter(|record| matches_session(record, request.session_id.as_deref()))
        .filter(|record| {
            request.include_resolved
                || (matches!(
                    record.status,
                    DecisionStatus::Pending | DecisionStatus::Dispatching
                ) && !is_expired(record, now))
        })
        .collect();
    let local_ids: BTreeSet<String> = decisions.iter().map(|record| record.id.clone()).collect();
    if let Ok(projected) = projection::list(host).await {
        for item in projected {
            let record = item.decision;
            if local_ids.contains(&record.id)
                || !matches_session(&record, request.session_id.as_deref())
                || !(request.include_resolved || projection::pending(&record, now))
            {
                continue;
            }
            decisions.push(record);
        }
    }
    decisions.sort_by_key(|record| record.created_at_ms);
    Ok(ListDecisionsRes { decisions })
}

pub(crate) async fn get_record<H: Host>(
    host: &H,
    request: GetDecisionReq,
) -> Result<GetDecisionRes, HostError> {
    Ok(GetDecisionRes {
        decision: load_record(host, &request.id).await?,
    })
}

pub(crate) async fn load_record<H: Host>(
    host: &H,
    id: &str,
) -> Result<Option<DecisionRecord>, HostError> {
    let Some(value) = store::get_value(host, &store::record_key(id)).await? else {
        return Ok(None);
    };
    decode(value).map(Some)
}

async fn require_record<H: Host>(host: &H, id: &str) -> Result<DecisionRecord, HostError> {
    load_record(host, id).await?.ok_or_else(|| {
        HostError::new("request_not_found", "This decision request was not found.")
    })
}

async fn ensure_pending<H: Host>(host: &H, record: &mut DecisionRecord) -> Result<(), HostError> {
    if record.status == DecisionStatus::Dispatching {
        return Err(HostError::new(
            "request_not_pending",
            "This decision is already being resolved.",
        ));
    }
    if record.status != DecisionStatus::Pending {
        return Err(HostError::new(
            "request_not_pending",
            "This decision has already been resolved.",
        ));
    }
    if is_expired(record, now_ms()) {
        let old = record.clone();
        record.status = DecisionStatus::Expired;
        record.result = Some(DecisionResult {
            action_id: None,
            answers: record.answers.clone(),
            ok: false,
            summary: "Expired".to_owned(),
            output: "This decision request expired. Ask the agent to retry.".to_owned(),
            data: Value::Null,
            resolved_at_ms: now_ms(),
        });
        save_update(host, &old, record).await?;
        emit_record_updated(host, record).await;
        let _ = finish_tool_binding(host, record.clone()).await;
        return Err(HostError::new(
            "request_expired",
            "This decision request expired. Ask the agent to retry.",
        ));
    }
    Ok(())
}

fn is_expired(record: &DecisionRecord, now: u64) -> bool {
    record.expires_at_ms.is_some_and(|expires| now > expires)
}

fn matches_session(record: &DecisionRecord, session_id: Option<&str>) -> bool {
    let Some(session_id) = session_id.filter(|id| !id.trim().is_empty()) else {
        return true;
    };
    record.request.session_id == session_id || record.request.root_session_id == session_id
}

pub(crate) async fn save_update<H: Host>(
    host: &H,
    old: &DecisionRecord,
    record: &DecisionRecord,
) -> Result<(), HostError> {
    let saved = store::compare_put(
        host,
        &store::record_key(&record.id),
        Some(encode(old)?),
        encode(record)?,
    )
    .await?;
    if saved {
        Ok(())
    } else {
        Err(HostError::new(
            "decision_changed",
            "This decision changed. Reload and try again.",
        ))
    }
}

pub(crate) async fn select_option<H: Host>(
    host: &H,
    request: DecisionSelectReq,
) -> Result<DecisionRecord, HostError> {
    let mut record = require_record(host, &request.request_id).await?;
    ensure_pending(host, &mut record).await?;
    let old = record.clone();
    let step = current_step(&record)?.clone();
    if step.id != request.step_id {
        return Err(HostError::new(
            "stale_step",
            "This question has moved to a different step.",
        ));
    }
    let selected = updated_selection(&step.input, &record, &request.option_id)?;
    upsert_answer(&mut record.answers, &step.id, selected, None);
    save_update(host, &old, &record).await?;
    emit_record_updated(host, &record).await;
    Ok(record)
}

fn updated_selection(
    input: &DecisionInput,
    record: &DecisionRecord,
    option_id: &str,
) -> Result<Vec<String>, HostError> {
    match input {
        DecisionInput::SingleChoice { options, allow_text } => {
            if !allow_text || !option_id.is_empty() {
                ensure_option(options, option_id)?;
            }
            Ok(vec![option_id.to_owned()])
        }
        DecisionInput::MultiChoice {
            options, max, ..
        } => {
            ensure_option(options, option_id)?;
            let mut current: BTreeSet<String> = record
                .answers
                .iter()
                .find(|answer| answer.step_id == current_step_id(record))
                .map(|answer| answer.selected.iter().cloned().collect())
                .unwrap_or_default();
            if !current.remove(option_id) {
                current.insert(option_id.to_owned());
            }
            if let Some(max) = *max
                && current.len() > max as usize
            {
                return Err(HostError::new(
                    "invalid_argument",
                    format!("Select at most {max} option(s)."),
                ));
            }
            Ok(options
                .iter()
                .filter(|option| current.contains(&option.id))
                .map(|option| option.id.clone())
                .collect())
        }
        DecisionInput::Text { .. } => Err(HostError::new(
            "invalid_argument",
            "This step accepts text, not an option.",
        )),
    }
}

fn ensure_option(
    options: &[nacho_contracts::decision::DecisionOption],
    option_id: &str,
) -> Result<(), HostError> {
    if options.iter().any(|option| option.id == option_id) {
        Ok(())
    } else {
        Err(HostError::new(
            "invalid_argument",
            format!("Unknown option `{option_id}`"),
        ))
    }
}

fn upsert_answer(
    answers: &mut Vec<DecisionStepAnswer>,
    step_id: &str,
    selected: Vec<String>,
    text: Option<String>,
) {
    if let Some(existing) = answers.iter_mut().find(|answer| answer.step_id == step_id) {
        existing.selected = selected;
        existing.text = text;
    } else {
        answers.push(DecisionStepAnswer {
            step_id: step_id.to_owned(),
            selected,
            text,
        });
    }
}

pub(crate) async fn previous_step<H: Host>(
    host: &H,
    request: DecisionNextReq,
) -> Result<DecisionRecord, HostError> {
    let mut record = require_record(host, &request.request_id).await?;
    ensure_pending(host, &mut record).await?;
    if record.step == 0 || request.step_id.as_deref() != Some(&current_step(&record)?.id) {
        return Err(HostError::new(
            "stale_step",
            "This question is no longer on that step.",
        ));
    }
    let old = record.clone();
    record.step -= 1;
    save_update(host, &old, &record).await?;
    emit_record_updated(host, &record).await;
    Ok(record)
}

pub(crate) async fn next_step<H: Host>(
    host: &H,
    request: DecisionNextReq,
) -> Result<DecisionRecord, HostError> {
    let mut record = require_record(host, &request.request_id).await?;
    ensure_pending(host, &mut record).await?;
    let old = record.clone();
    let steps = questionnaire_steps(&record)?.to_vec();
    let index = record.step as usize;
    let step = steps
        .get(index)
        .ok_or_else(|| HostError::new("invalid_state", "Questionnaire step is missing."))?;
    if request
        .step_id
        .as_deref()
        .is_some_and(|step_id| step_id != step.id)
    {
        return Err(HostError::new(
            "stale_step",
            "This question has moved to a different step.",
        ));
    }
    let answer = build_step_answer(&record, step, &request);
    validate_step_answer(step, &answer)?;
    upsert_answer(
        &mut record.answers,
        &step.id,
        answer.selected,
        answer.text,
    );
    if index + 1 >= steps.len() {
        finalize_questionnaire(&mut record, &steps);
        save_update(host, &old, &record).await?;
        emit_record_updated(host, &record).await;
        return Ok(finish_tool_binding(host, record).await);
    }
    record.step += 1;
    save_update(host, &old, &record).await?;
    emit_record_updated(host, &record).await;
    Ok(record)
}

pub(crate) fn can_dismiss_question(record: &DecisionRecord) -> bool {
    record.request.tool.is_some() || crate::external::is_external(record)
}

pub(crate) async fn resolve_decision<H: Host>(
    host: &H,
    request_id: &str,
    action_id: Option<String>,
    answers: Vec<DecisionStepAnswer>,
) -> Result<DecisionRecord, HostError> {
    let mut record = require_record(host, request_id).await?;
    ensure_pending(host, &mut record).await?;
    let old = record.clone();
    match record.request.kind.clone() {
        DecisionKind::Approval { actions } => {
            let context = PendingContext {
                old,
                record,
                answers,
            };
            resolve_approval(host, context, actions, action_id).await
        }
        DecisionKind::Questionnaire { .. }
            if can_dismiss_question(&record)
                && answers.is_empty()
                && matches!(action_id.as_deref(), Some("cancel" | "decline")) =>
        {
            dismiss_question(host, old, record, action_id.as_deref() == Some("decline")).await
        }
        DecisionKind::Questionnaire { steps, .. } => {
            resolve_questionnaire(host, old, record, steps, answers).await
        }
    }
}

async fn dismiss_question<H: Host>(
    host: &H,
    old: DecisionRecord,
    mut record: DecisionRecord,
    declined: bool,
) -> Result<DecisionRecord, HostError> {
    let (status, summary) = if declined {
        (DecisionStatus::Rejected, "Question declined")
    } else {
        (DecisionStatus::Cancelled, "Question cancelled")
    };
    record.status = status;
    record.result = Some(DecisionResult {
        action_id: None,
        answers: Vec::new(),
        ok: false,
        summary: summary.to_owned(),
        output: "No answer was provided.".to_owned(),
        data: Value::Null,
        resolved_at_ms: now_ms(),
    });
    save_update(host, &old, &record).await?;
    emit_record_updated(host, &record).await;
    Ok(finish_tool_binding(host, record).await)
}

async fn resolve_questionnaire<H: Host>(
    host: &H,
    old: DecisionRecord,
    mut record: DecisionRecord,
    steps: Vec<DecisionStep>,
    answers: Vec<DecisionStepAnswer>,
) -> Result<DecisionRecord, HostError> {
    if answers.is_empty() {
        return Err(HostError::new(
            "invalid_argument",
            "Answers are required to resolve this questionnaire.",
        ));
    }
    let normalized = normalize_answers(&steps, &answers)?;
    record.answers = normalized;
    finalize_questionnaire(&mut record, &steps);
    save_update(host, &old, &record).await?;
    emit_record_updated(host, &record).await;
    Ok(finish_tool_binding(host, record).await)
}

fn normalize_answers(
    steps: &[DecisionStep],
    answers: &[DecisionStepAnswer],
) -> Result<Vec<DecisionStepAnswer>, HostError> {
    let mut out = Vec::with_capacity(steps.len());
    for step in steps {
        let answer = answers
            .iter()
            .find(|answer| answer.step_id == step.id)
            .cloned()
            .unwrap_or_else(|| DecisionStepAnswer {
                step_id: step.id.clone(),
                selected: Vec::new(),
                text: None,
            });
        validate_step_answer(step, &answer)?;
        out.push(answer);
    }
    Ok(out)
}

fn finalize_questionnaire(record: &mut DecisionRecord, steps: &[DecisionStep]) {
    let answers = record.answers.clone();
    let output = format_answers(steps, &answers);
    record.status = DecisionStatus::Resolved;
    record.result = Some(DecisionResult {
        action_id: None,
        answers: answers.clone(),
        ok: true,
        summary: "Answers sent".to_owned(),
        output,
        data: json!({ "answers": answers }),
        resolved_at_ms: now_ms(),
    });
}

fn format_answers(steps: &[DecisionStep], answers: &[DecisionStepAnswer]) -> String {
    let mut lines = Vec::with_capacity(steps.len());
    for step in steps {
        let answer = answers.iter().find(|answer| answer.step_id == step.id);
        let value = match (&step.input, answer) {
            (DecisionInput::SingleChoice { .. }, Some(answer))
            | (DecisionInput::MultiChoice { .. }, Some(answer)) => {
                if let Some(text) = &answer.text
                    && answer.selected.is_empty()
                    && matches!(step.input, DecisionInput::SingleChoice { allow_text: true, .. })
                {
                    text.clone()
                } else if answer.selected.is_empty() {
                    "(no answer)".to_owned()
                } else {
                    answer.selected.join(", ")
                }
            }
            (DecisionInput::Text { .. }, Some(answer)) => answer
                .text
                .clone()
                .unwrap_or_else(|| "(no answer)".to_owned()),
            (_, None) => "(no answer)".to_owned(),
        };
        lines.push(format!("{} ({}): {}", step.id, step.title, value));
    }
    lines.join("\n")
}

struct PendingContext {
    old: DecisionRecord,
    record: DecisionRecord,
    answers: Vec<DecisionStepAnswer>,
}

struct HandlerContext {
    record: DecisionRecord,
    action: DecisionAction,
    answers: Vec<DecisionStepAnswer>,
}

async fn resolve_approval<H: Host>(
    host: &H,
    context: PendingContext,
    actions: Vec<DecisionAction>,
    action_id: Option<String>,
) -> Result<DecisionRecord, HostError> {
    let action_id = action_id
        .map(|id| id.trim().to_owned())
        .filter(|id| !id.is_empty())
        .ok_or_else(|| HostError::new("invalid_argument", "action_id is required"))?;
    let action = actions
        .iter()
        .find(|action| action.id == action_id)
        .cloned()
        .ok_or_else(|| HostError::new("invalid_argument", "Unknown decision action."))?;
    if action.ui_action.is_some() {
        return Err(HostError::new(
            "invalid_action",
            "This action opens a UI destination instead of resolving the decision.",
        ));
    }
    if context.record.request.handler.is_none() {
        return finish_direct_approval(host, context, action).await;
    }
    resolve_with_handler(host, context, action).await
}

async fn finish_direct_approval<H: Host>(
    host: &H,
    context: PendingContext,
    action: DecisionAction,
) -> Result<DecisionRecord, HostError> {
    let PendingContext {
        old,
        mut record,
        answers,
    } = context;
    record.status = if action.accepted {
        DecisionStatus::Resolved
    } else {
        DecisionStatus::Rejected
    };
    record.result = Some(DecisionResult {
        action_id: Some(action.id.clone()),
        answers,
        ok: action.accepted,
        summary: action.label.clone(),
        output: action.label.clone(),
        data: json!({ "action_id": action.id }),
        resolved_at_ms: now_ms(),
    });
    save_update(host, &old, &record).await?;
    emit_record_updated(host, &record).await;
    Ok(finish_tool_binding(host, record).await)
}

async fn resolve_with_handler<H: Host>(
    host: &H,
    context: PendingContext,
    action: DecisionAction,
) -> Result<DecisionRecord, HostError> {
    let service = context.record.request.handler.service.clone().unwrap_or_default();
    let method = context.record.request.handler.method.clone();
    let dispatching = DecisionRecord {
        status: DecisionStatus::Dispatching,
        ..context.record.clone()
    };
    save_update(host, &context.old, &dispatching).await?;
    emit_record_updated(host, &dispatching).await;
    let handler_req = DecisionHandlerReq {
        request_id: dispatching.id.clone(),
        action_id: Some(action.id.clone()),
        answers: context.answers.clone(),
    };
    let response = call_json::<_, _, Value>(host, &service, &method, &handler_req).await;
    let handler_result = match response {
        Ok(value) => decode::<DecisionHandlerRes>(value),
        Err(error) => Err(error),
    };
    let handler_context = HandlerContext {
        record: dispatching.clone(),
        action,
        answers: context.answers,
    };
    match handler_result {
        Ok(result) => finish_handler_result(host, dispatching, handler_context, result).await,
        Err(error) => finish_handler_error(host, dispatching, handler_context, &error).await,
    }
}

async fn finish_handler_result<H: Host>(
    host: &H,
    dispatching: DecisionRecord,
    context: HandlerContext,
    result: DecisionHandlerRes,
) -> Result<DecisionRecord, HostError> {
    let HandlerContext {
        mut record,
        action,
        answers,
    } = context;
    let status = result
        .status
        .unwrap_or(if result.ok { DecisionStatus::Resolved } else { DecisionStatus::Failed });
    let summary = if result.summary.trim().is_empty() {
        action.label.clone()
    } else {
        result.summary
    };
    record.status = status;
    record.result = Some(DecisionResult {
        action_id: Some(action.id),
        answers,
        ok: result.ok,
        summary,
        output: result.output,
        data: result.data,
        resolved_at_ms: now_ms(),
    });
    save_update(host, &dispatching, &record).await?;
    emit_record_updated(host, &record).await;
    Ok(finish_tool_binding(host, record).await)
}

async fn finish_handler_error<H: Host>(
    host: &H,
    dispatching: DecisionRecord,
    context: HandlerContext,
    error: &HostError,
) -> Result<DecisionRecord, HostError> {
    let HandlerContext {
        mut record,
        action,
        answers,
    } = context;
    record.status = DecisionStatus::Failed;
    record.result = Some(DecisionResult {
        action_id: Some(action.id),
        answers,
        ok: false,
        summary: format!("Decision action failed: {}", error.message),
        output: error.message.clone(),
        data: Value::Null,
        resolved_at_ms: now_ms(),
    });
    save_update(host, &dispatching, &record).await?;
    emit_record_updated(host, &record).await;
    Ok(finish_tool_binding(host, record).await)
}

pub(crate) fn uses_text(step: &DecisionStep, answer: Option<&DecisionStepAnswer>) -> bool {
    match &step.input {
        DecisionInput::Text { .. } => true,
        DecisionInput::SingleChoice {
            allow_text: true, ..
        } => answer.is_some_and(|a| a.text.is_some() || a.selected.iter().any(String::is_empty)),
        _ => false,
    }
}

fn build_step_answer(
    record: &DecisionRecord,
    step: &DecisionStep,
    request: &DecisionNextReq,
) -> DecisionStepAnswer {
    let previous = record
        .answers
        .iter()
        .find(|answer| answer.step_id == step.id);
    if !uses_text(step, previous) {
        return DecisionStepAnswer {
            step_id: step.id.clone(),
            selected: previous
                .map(|answer| answer.selected.clone())
                .unwrap_or_default(),
            text: None,
        };
    }
    let default_value = match &step.input {
        DecisionInput::Text { default_value, .. } => default_value.clone(),
        _ => None,
    };
    let value = request
        .text
        .as_deref()
        .map(str::to_owned)
        .or_else(|| {
            request
                .fields
                .get(step_field_id(&record.id, &step.id))
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .or_else(|| {
            request
                .fields
                .get(&step.id)
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .or_else(|| previous.and_then(|answer| answer.text.clone()))
        .or(default_value)
        .unwrap_or_default();
    let trimmed = value.trim().to_owned();
    DecisionStepAnswer {
        step_id: step.id.clone(),
        selected: Vec::new(),
        text: (!trimmed.is_empty()).then_some(trimmed),
    }
}

pub(crate) fn step_field_id(request_id: &str, step_id: &str) -> String {
    format!("decision-{request_id}-{step_id}")
}

fn validate_step_answer(step: &DecisionStep, answer: &DecisionStepAnswer) -> Result<(), HostError> {
    match &step.input {
        DecisionInput::SingleChoice {
            allow_text: true, ..
        } if answer.selected.is_empty()
            && answer.text.as_ref().is_some_and(|s| !s.trim().is_empty()) =>
        {
            Ok(())
        }
        DecisionInput::SingleChoice { options, .. } => validate_single(options, &answer.selected),
        DecisionInput::MultiChoice {
            options,
            min,
            max,
            required,
        } => validate_multi(options, &answer.selected, *min, *max, *required),
        DecisionInput::Text {
            required,
            max_length,
            ..
        } => {
            let length = answer
                .text
                .as_deref()
                .map(|text| text.chars().count())
                .unwrap_or_default();
            if *required && length == 0 {
                return Err(HostError::new(
                    "invalid_argument",
                    "An answer is required for this question.",
                ));
            }
            if let Some(max) = *max_length
                && length > max as usize
            {
                return Err(HostError::new(
                    "invalid_argument",
                    format!("Answer must be at most {max} characters."),
                ));
            }
            Ok(())
        }
    }
}

fn validate_single(
    options: &[nacho_contracts::decision::DecisionOption],
    selected: &[String],
) -> Result<(), HostError> {
    if selected.len() != 1 || !options.iter().any(|option| option.id == selected[0]) {
        return Err(HostError::new(
            "invalid_argument",
            "Choose one option to continue.",
        ));
    }
    Ok(())
}

fn validate_multi(
    options: &[nacho_contracts::decision::DecisionOption],
    selected: &[String],
    min: Option<u32>,
    max: Option<u32>,
    required: bool,
) -> Result<(), HostError> {
    let unique: BTreeSet<&String> = selected.iter().collect();
    if unique.len() != selected.len() {
        return Err(HostError::new(
            "invalid_argument",
            "Duplicate selections are not allowed.",
        ));
    }
    if selected
        .iter()
        .any(|id| !options.iter().any(|option| option.id == *id))
    {
        return Err(HostError::new(
            "invalid_argument",
            "Unknown selected option.",
        ));
    }
    let count = selected.len() as u32;
    if required && count == 0 {
        return Err(HostError::new(
            "invalid_argument",
            "Select at least one option to continue.",
        ));
    }
    if let Some(min) = min
        && count < min
    {
        return Err(HostError::new(
            "invalid_argument",
            format!("Select at least {min} option(s)."),
        ));
    }
    if let Some(max) = max
        && count > max
    {
        return Err(HostError::new(
            "invalid_argument",
            format!("Select at most {max} option(s)."),
        ));
    }
    Ok(())
}

fn current_step(record: &DecisionRecord) -> Result<&DecisionStep, HostError> {
    let DecisionKind::Questionnaire { steps, .. } = &record.request.kind else {
        return Err(HostError::new(
            "invalid_state",
            "This decision is not a questionnaire.",
        ));
    };
    steps
        .get(record.step as usize)
        .ok_or_else(|| HostError::new("invalid_state", "Questionnaire step is missing."))
}

fn current_step_id(record: &DecisionRecord) -> String {
    current_step(record)
        .map(|step| step.id.clone())
        .unwrap_or_default()
}

fn questionnaire_steps(record: &DecisionRecord) -> Result<&[DecisionStep], HostError> {
    match &record.request.kind {
        DecisionKind::Questionnaire { steps, .. } => Ok(steps),
        DecisionKind::Approval { .. } => Err(HostError::new(
            "invalid_state",
            "This decision is not a questionnaire.",
        )),
    }
}

async fn finish_tool_binding<H: Host>(host: &H, record: DecisionRecord) -> DecisionRecord {
    let binding = record.request.tool.clone();
    let delivery = if let Some(tool) = &binding
        && let Some(mode) = tool.question
    {
        crate::questions::deliver(host, &record, tool, mode).await
    } else {
        resolve_tool_binding(host, binding.as_ref(), record_to_tool_result(&record)).await
    };
    match delivery {
        Ok(()) => record,
        Err(error) => fail_delivery(host, record, &error).await,
    }
}

async fn fail_delivery<H: Host>(
    host: &H,
    mut record: DecisionRecord,
    error: &HostError,
) -> DecisionRecord {
    let old = record.clone();
    let previous = record.result.clone();
    let answers = previous
        .as_ref()
        .map(|result| result.answers.clone())
        .filter(|answers| !answers.is_empty())
        .unwrap_or_else(|| record.answers.clone());
    let output = previous
        .as_ref()
        .map(|result| result.output.clone())
        .unwrap_or_default();
    let output = if output.trim().is_empty() {
        format!("Delivery failed: {}", error.message)
    } else {
        format!("{output}\n\nDelivery failed: {}", error.message)
    };
    record.status = DecisionStatus::Failed;
    record.result = Some(DecisionResult {
        action_id: previous.as_ref().and_then(|result| result.action_id.clone()),
        answers,
        ok: false,
        summary: format!("Could not deliver decision result: {}", error.message),
        output,
        data: previous
            .as_ref()
            .map(|result| result.data.clone())
            .unwrap_or(Value::Null),
        resolved_at_ms: now_ms(),
    });
    if save_update(host, &old, &record).await.is_ok() {
        emit_record_updated(host, &record).await;
    }
    record
}

fn record_to_tool_result(record: &DecisionRecord) -> InvokeToolRes {
    let result = record.result.as_ref();
    InvokeToolRes {
        ok: result.is_some_and(|value| value.ok),
        summary: result
            .map(|value| value.summary.clone())
            .unwrap_or_else(|| record.request.title.clone()),
        output: result
            .map(|value| value.output.clone())
            .unwrap_or_default(),
        file_path: None,
        additions: 0,
        deletions: 0,
        backend_used: None,
        exit_code: None,
        images: Vec::new(),
        pending: None,
    }
}

pub(crate) async fn resolve_tool_binding<H: Host>(
    host: &H,
    binding: Option<&DecisionToolBinding>,
    result: InvokeToolRes,
) -> Result<(), HostError> {
    let Some(binding) = binding else {
        return Ok(());
    };
    if !binding.external && binding.turn_id.is_some() && !binding.call_id.is_empty() {
        let request = ResolvePendingToolReq {
            session_id: binding.session_id.clone(),
            call_id: binding.call_id.clone(),
            result,
        };
        return call_void(host, services::LOOP, "resolve_tool_approval", &request).await;
    }
    let body = format!(
        "[User decision]\n{}\n{}\nContinue.",
        result.summary, result.output
    );
    let request = SendThreadReq {
        automation: None,
        thread_id: binding.session_id.clone(),
        message: body,
        mode: ThreadSendMode::Auto,
    };
    call_json::<_, _, Value>(host, services::ORCHESTRATION, "send_to_thread", &request)
        .await
        .map(|_| ())
}

pub(crate) async fn cancel_session<H: Host>(host: &H, session_id: &str) -> Result<(), HostError> {
    let items: Vec<(String, DecisionRecord)> = store::list_prefix(host, "request:").await?;
    let mut changed_roots = BTreeSet::new();
    for (_, mut record) in items {
        let matches = record.request.session_id == session_id
            || record.request.root_session_id == session_id;
        if matches && record.status == DecisionStatus::Pending {
            let old = record.clone();
            record.status = DecisionStatus::Cancelled;
            record.result = Some(DecisionResult {
                action_id: None,
                answers: record.answers.clone(),
                ok: false,
                summary: "Cancelled".to_owned(),
                output: "The turn was cancelled.".to_owned(),
                data: Value::Null,
                resolved_at_ms: now_ms(),
            });
            if save_update(host, &old, &record).await.is_ok() {
                changed_roots.insert(record_root(&record));
            }
        }
    }
    for root in changed_roots {
        emit_updated(host, &root).await;
    }
    Ok(())
}

pub(crate) async fn recover_interrupted<H: Host>(host: &H) {
    let Ok(items) = store::list_prefix::<DecisionRecord, H>(host, "request:").await else {
        return;
    };
    let mut changed_roots = BTreeSet::new();
    for (_, mut record) in items {
        if record.status != DecisionStatus::Dispatching {
            continue;
        }
        let old = record.clone();
        record.status = DecisionStatus::Failed;
        record.result = Some(DecisionResult {
            action_id: None,
            answers: record.answers.clone(),
            ok: false,
            summary: "Outcome unknown after interruption".to_owned(),
            output: "Nacho interrupted this decision while it was being resolved.".to_owned(),
            data: Value::Null,
            resolved_at_ms: now_ms(),
        });
        if save_update(host, &old, &record).await.is_ok() {
            changed_roots.insert(record_root(&record));
            let _ = finish_tool_binding(host, record).await;
        }
    }
    for root in changed_roots {
        emit_updated(host, &root).await;
    }
}

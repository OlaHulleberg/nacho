use nacho_contracts::decision::{
    CreateDecisionReq, DecisionNextReq, DecisionRecord, DecisionSelectReq, DecisionStatus,
    GetDecisionReq, ListDecisionsReq, ResolveDecisionReq,
};
use nacho_contracts::runtime::RuntimeDecisionActionReq;
use nacho_contracts::services;
use nacho_contracts::tools::{CancelTurnReq, InvokeToolReq};
use nacho_contracts::ui::{UiActionReq, UiActionRes};
use serde_json::Value;

use crate::ask;
use crate::host::{Host, HostError, call_json, decode, encode};
use crate::projection;
use crate::resolve;
use crate::ui;

pub(crate) async fn mount<H: Host>(host: &H) -> Result<(), HostError> {
    ask::register_tools(host).await;
    ui::register(host).await;
    resolve::recover_interrupted(host).await;
    Ok(())
}

pub(crate) async fn unmount<H: Host>(host: &H) -> Result<(), HostError> {
    ask::unregister_tools(host).await;
    ui::unregister(host).await;
    Ok(())
}

pub(crate) async fn on_event<H: Host>(
    host: &H,
    topic: &str,
    data: Value,
) -> Result<(), HostError> {
    if topic == nacho_contracts::topics::AGENT_QUESTION {
        return crate::questions::receive(host, decode(data)?).await;
    }
    if topic == nacho_contracts::topics::AGENT_CANCEL_REQUESTED
        && let Ok(request) = decode::<CancelTurnReq>(data)
    {
        resolve::cancel_session(host, &request.session_id).await?;
    }
    Ok(())
}

pub(crate) async fn dispatch<H: Host>(
    host: &H,
    service: &str,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    if service != services::DECISIONS {
        return Err(unknown(service, method));
    }
    match method {
        "supports_questions" => Ok(Value::Bool(true)),
        "external" => crate::external::dispatch(host, input).await,
        "create" => {
            encode(&resolve::create_record(host, decode::<CreateDecisionReq>(input)?).await?)
        }
        "list" => encode(&resolve::list_records(host, decode::<ListDecisionsReq>(input)?).await?),
        "get" => encode(&resolve::get_record(host, decode::<GetDecisionReq>(input)?).await?),
        "resolve" => {
            let request = decode::<ResolveDecisionReq>(input)?;
            if let Some(response) =
                projected_response(host, &request.request_id, "resolve", encode(&request)?).await?
            {
                return encode(&response);
            }
            encode(
                &resolve::resolve_decision(
                    host,
                    &request.request_id,
                    request.action_id,
                    request.answers,
                )
                .await?,
            )
        }
        "invoke_tool" => encode(&ask::invoke_tool(host, decode::<InvokeToolReq>(input)?).await?),
        "render_ui" => ui::render(host, input).await,
        "ui_action" => encode(&ui_action(host, decode::<UiActionReq>(input)?).await?),
        _ => Err(unknown(service, method)),
    }
}

async fn ui_action<H: Host>(host: &H, request: UiActionReq) -> Result<UiActionRes, HostError> {
    if let Some(request_id) = action_request_id(&request.action_id, &request.payload)
        && let Some(response) = projected_response(
            host,
            &request_id,
            &request.action_id,
            request.payload.clone(),
        )
        .await?
    {
        return Ok(response);
    }
    match request.action_id.as_str() {
        "resolve" => resolve_action(host, &request.payload).await,
        "select_option" => select_action(host, &request.payload).await,
        "previous_step" | "next_step" => {
            let step = match decode(request.payload) {
                Ok(step) => step,
                Err(error) => return Ok(failed(&error.message)),
            };
            step_action(host, step, request.action_id == "previous_step").await
        }
        id if let Some(request_id) = id.strip_prefix("submit_text:") => {
            let Some(step) = text_submission(request_id, &request.payload) else {
                return Ok(failed("This answer no longer matches the question."));
            };
            step_action(host, step, false).await
        }
        "accept" | "reject" | "always" | "always_accept" | "always_accept_thread" => {
            let request_id = request
                .payload
                .get("request_id")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let answers = request
                .payload
                .get("answers")
                .cloned()
                .unwrap_or_else(|| serde_json::json!([]));
            resolve_action(
                host,
                &serde_json::json!({
                    "request_id": request_id,
                    "action_id": request.action_id,
                    "answers": answers
                }),
            )
            .await
        }
        other => Ok(failed(&format!("unsupported decision action {other}"))),
    }
}


fn action_request_id(action_id: &str, payload: &Value) -> Option<String> {
    if let Some(id) = payload
        .get("request_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
    {
        return Some(id.to_owned());
    }
    action_id
        .strip_prefix("submit_text:")
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
}

fn valid_action(action_id: &str, request_id: &str, payload: &Value) -> bool {
    let id = action_id.trim();
    if id == "resolve" || id == "select_option" || id == "previous_step" || id == "next_step" {
        return payload
            .get("request_id")
            .and_then(Value::as_str)
            .is_none_or(|value| value == request_id);
    }
    if let Some(target) = id.strip_prefix("submit_text:") {
        return target == request_id;
    }
    matches!(
        id,
        "accept" | "reject" | "always" | "always_accept" | "always_accept_thread"
    ) && payload
        .get("request_id")
        .and_then(Value::as_str)
        .is_none_or(|value| value == request_id)
}

async fn projected_response<H: Host>(
    host: &H,
    request_id: &str,
    action_id: &str,
    payload: Value,
) -> Result<Option<UiActionRes>, HostError> {
    if resolve::load_record(host, request_id).await?.is_some() {
        return Ok(None);
    }
    let Some(projected) = projection::find(host, request_id).await? else {
        return Ok(None);
    };
    if projected.decision.id != request_id || !valid_action(action_id, request_id, &payload) {
        return Ok(Some(failed("This decision action is not valid for the selected item.")));
    }
    let request = RuntimeDecisionActionReq {
        runtime_id: projected.runtime_id,
        root_session_id: projected.root_session_id,
        session_id: Some(projected.decision.request.session_id.clone()),
        decision_id: projected.decision.id,
        action_id: action_id.to_owned(),
        payload,
    };
    match call_json::<_, _, UiActionRes>(host, services::RUNTIMES, "decision_action", &request)
        .await
    {
        Ok(response) => Ok(Some(response)),
        Err(error) => Ok(Some(failed(&error.message))),
    }
}

async fn resolve_action<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let request: ResolveDecisionReq = match decode(payload.clone()) {
        Ok(request) => request,
        Err(error) => return Ok(failed(&error.message)),
    };
    match resolve::resolve_decision(host, &request.request_id, request.action_id, request.answers)
        .await
    {
        Ok(record) => Ok(record_result(record)),
        Err(error) => Ok(failed(&error.message)),
    }
}

async fn select_action<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let request: DecisionSelectReq = match decode(payload.clone()) {
        Ok(request) => request,
        Err(error) => return Ok(failed(&error.message)),
    };
    match resolve::select_option(host, request).await {
        Ok(record) => Ok(ok_result(record, None)),
        Err(error) => Ok(failed(&error.message)),
    }
}

fn text_submission(id: &str, payload: &Value) -> Option<DecisionNextReq> {
    let fields = payload.get("fields").and_then(Value::as_object);
    let field = payload
        .get("field_id")
        .and_then(Value::as_str)
        .or_else(|| fields?.keys().next().map(String::as_str))?;
    let step = field.strip_prefix(&resolve::step_field_id(id, ""))?;
    let text = payload
        .get("text")
        .or_else(|| fields?.get(field))?
        .as_str()?;
    Some(DecisionNextReq {
        request_id: id.to_owned(),
        step_id: Some(step.to_owned()),
        text: Some(text.to_owned()),
        fields: Value::Null,
    })
}

async fn step_action<H: Host>(
    host: &H,
    request: DecisionNextReq,
    back: bool,
) -> Result<UiActionRes, HostError> {
    let field = request
        .step_id
        .as_ref()
        .map(|step| resolve::step_field_id(&request.request_id, step))
        .filter(|id| request.text.is_some() || request.fields.get(id).is_some());
    let result = if back {
        resolve::previous_step(host, request).await
    } else {
        resolve::next_step(host, request).await
    };
    match result {
        Ok(record) => {
            let message = (record.status == DecisionStatus::Resolved)
                .then(|| record.result.as_ref().map(|result| result.summary.clone()))
                .flatten();
            Ok(ok_result(record, message))
        }
        Err(error) => {
            let mut response = failed(&error.message);
            if error.code == "invalid_argument"
                && let Some(field) = field
            {
                response.data = serde_json::json!({ "invalid_field": field });
            }
            Ok(response)
        }
    }
}

fn record_result(record: DecisionRecord) -> UiActionRes {
    let result = record.result.as_ref();
    let ok = result.is_some_and(|value| value.ok)
        || matches!(record.status, DecisionStatus::Rejected | DecisionStatus::Resolved);
    let message = result.map(|value| value.summary.clone());
    UiActionRes {
        ok,
        message,
        data: encode(&record).unwrap_or(Value::Null),
    }
}

fn ok_result(record: DecisionRecord, message: Option<String>) -> UiActionRes {
    UiActionRes {
        ok: true,
        message,
        data: encode(&record).unwrap_or(Value::Null),
    }
}

fn failed(message: &str) -> UiActionRes {
    UiActionRes {
        ok: false,
        message: Some(message.to_owned()),
        data: Value::Null,
    }
}

fn unknown(service: &str, method: &str) -> HostError {
    HostError::new(
        "unknown_method",
        format!("unsupported call {service}.{method}"),
    )
}

use nacho_contracts::decision::{
    CreateDecisionReq, DecisionNextReq, DecisionRecord, DecisionSelectReq, DecisionStatus,
    GetDecisionReq, ListDecisionsReq, ResolveDecisionReq,
};
use nacho_contracts::services;
use nacho_contracts::tools::{CancelTurnReq, InvokeToolReq};
use nacho_contracts::ui::{UiActionReq, UiActionRes};
use serde_json::Value;

use crate::ask;
use crate::host::{Host, HostError, decode, encode};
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
        "create" => encode(&resolve::create_record(host, decode::<CreateDecisionReq>(input)?).await?),
        "list" => encode(&resolve::list_records(host, decode::<ListDecisionsReq>(input)?).await?),
        "get" => encode(&resolve::get_record(host, decode::<GetDecisionReq>(input)?).await?),
        "resolve" => {
            let request = decode::<ResolveDecisionReq>(input)?;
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
    match request.action_id.as_str() {
        "resolve" => resolve_action(host, &request.payload).await,
        "select_option" => select_action(host, &request.payload).await,
        "next_step" => next_action(host, &request.payload).await,
        other => Ok(failed(&format!("unsupported decision action {other}"))),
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

async fn next_action<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let request: DecisionNextReq = match decode(payload.clone()) {
        Ok(request) => request,
        Err(error) => return Ok(failed(&error.message)),
    };
    match resolve::next_step(host, request).await {
        Ok(record) => {
            let message = (record.status == DecisionStatus::Resolved)
                .then(|| record.result.as_ref().map(|result| result.summary.clone()))
                .flatten();
            Ok(ok_result(record, message))
        }
        Err(error) => Ok(failed(&error.message)),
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

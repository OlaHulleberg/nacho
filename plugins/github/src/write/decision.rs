mod review;

use nacho_contracts::decision::{
    CreateDecisionReq, DecisionAction, DecisionActionStyle, DecisionHandler, DecisionHandlerRes,
    DecisionKind, DecisionRequest, DecisionStatus, DecisionUiAction,
};
use nacho_contracts::services;
use nacho_contracts::tools::InvokeToolRes;
use serde_json::json;

use super::{Decision, PENDING_TTL_MS, WriteRequest};
use crate::host::{Host, HostError, call_json};
use crate::manifest::ID;

pub(crate) async fn publish<H: Host>(host: &H, request: &WriteRequest) -> Result<(), HostError> {
    let payload = CreateDecisionReq {
        id: Some(request.id.clone()),
        request: decision_request(request),
    };
    let _: serde_json::Value = call_json(host, services::DECISIONS, "create", &payload).await?;
    Ok(())
}

fn decision_request(request: &WriteRequest) -> DecisionRequest {
    DecisionRequest {
        session_id: request.session_id.clone(),
        root_session_id: request.root_session_id.clone(),
        thread_title: request.thread_title.clone(),
        plugin_id: Some(ID.to_owned()),
        icon: Some(review::icon(&request.op).to_owned()),
        title: if request.warning.is_some() {
            "GitHub write access needed"
        } else {
            "GitHub write approval required"
        }
        .to_owned(),
        summary: request.summary.clone(),
        detail: request.detail.clone(),
        review: review::facts(request),
        inbox_label: Some(review::inbox_label(&request.op)),
        warning: request.warning.clone(),
        kind: DecisionKind::Approval {
            actions: approval_actions(request.warning.is_some()),
        },
        handler: DecisionHandler {
            service: Some(services::GITHUB.to_owned()),
            method: "resolve_decision".to_owned(),
        },
        tool: None,
        ttl_ms: Some(PENDING_TTL_MS),
    }
}

fn approval_actions(blocked: bool) -> Vec<DecisionAction> {
    let reject = DecisionAction {
        id: "reject".to_owned(),
        label: "Reject".to_owned(),
        icon: None,
        style: DecisionActionStyle::Ghost,
        accepted: false,
        ui_action: None,
    };
    if blocked {
        return vec![
            reject,
            DecisionAction {
                id: "open_settings".to_owned(),
                label: "Open GitHub settings".to_owned(),
                icon: Some("settings".to_owned()),
                style: DecisionActionStyle::Primary,
                accepted: true,
                ui_action: Some(DecisionUiAction {
                    service: "service.ui.conversation".to_owned(),
                    plugin_id: "nacho.ui.conversation".to_owned(),
                    action_id: "set_settings_tab".to_owned(),
                    payload: json!({ "tab": "github" }),
                }),
            },
        ];
    }
    vec![
        reject,
        action("accept", "Accept once", DecisionActionStyle::Primary),
        action(
            "always_accept",
            "Always accept for all threads",
            DecisionActionStyle::Secondary,
        ),
    ]
}

fn action(id: &str, label: &str, style: DecisionActionStyle) -> DecisionAction {
    DecisionAction {
        id: id.to_owned(),
        label: label.to_owned(),
        icon: Some(
            if style == DecisionActionStyle::Primary {
                "check"
            } else {
                "shield-off"
            }
            .to_owned(),
        ),
        style,
        accepted: true,
        ui_action: None,
    }
}

pub(crate) fn parse_action(action_id: Option<&str>) -> Result<Decision, HostError> {
    match action_id {
        Some("accept") => Ok(Decision::Accept),
        Some("always_accept") => Ok(Decision::Always),
        Some("reject") => Ok(Decision::Reject),
        _ => Err(HostError::new(
            "invalid_argument",
            "Unknown GitHub decision action.",
        )),
    }
}

pub(crate) fn handler_response(action: Decision, result: InvokeToolRes) -> DecisionHandlerRes {
    let status = match action {
        Decision::Reject => DecisionStatus::Rejected,
        Decision::Accept | Decision::Always if result.ok => DecisionStatus::Resolved,
        Decision::Accept | Decision::Always => DecisionStatus::Failed,
    };
    DecisionHandlerRes {
        status: Some(status),
        ok: result.ok,
        summary: result.summary,
        output: result.output,
        data: json!({ "ok": result.ok }),
    }
}

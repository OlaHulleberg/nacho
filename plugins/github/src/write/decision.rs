mod review;

use nacho_contracts::decision::{
    CreateDecisionReq, DecisionAction, DecisionActionStyle, DecisionHandler, DecisionHandlerRes,
    DecisionKind, DecisionRequest, DecisionStatus, DecisionToolBinding, DecisionUiAction,
};
use nacho_contracts::services;
use nacho_contracts::tools::InvokeToolRes;
use serde_json::json;

use super::{Decision, WriteRequest};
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
        } else if super::requires_program_approval(&request.op) {
            "Approve persistent CodeMode listener"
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
            actions: if super::requires_program_approval(&request.op) {
                approval_actions(false).into_iter().take(2).collect()
            } else {
                approval_actions(request.warning.is_some())
            },
        },
        handler: DecisionHandler {
            service: Some(services::GITHUB.to_owned()),
            method: "resolve_decision".to_owned(),
        },
        tool: Some(DecisionToolBinding {
            session_id: request.session_id.clone(),
            call_id: request.invocation.call_id.clone().unwrap_or_default(),
            turn_id: request.invocation.turn_id,
            external: request.invocation.external,
            question: None,
        }),
        ttl_ms: None,
    }
}

fn approval_actions(blocked: bool) -> Vec<DecisionAction> {
    let reject = DecisionAction {
        id: "reject".to_owned(),
        label: "Reject".to_owned(),
        icon: None,
        style: DecisionActionStyle::Ghost,
        accepted: false,
        description: None,
        menu_for: None,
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
                description: None,
                menu_for: None,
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
        action("accept", "Accept once", DecisionActionStyle::Secondary),
        DecisionAction {
            description: Some(
                "“Always accept” approves this and future GitHub writes in this thread only."
                    .to_owned(),
            ),
            icon: Some("check".to_owned()),
            ..action(
                "always_accept_thread",
                "Always accept",
                DecisionActionStyle::Primary,
            )
        },
        DecisionAction {
            description: Some("Accept now and set Full access.".to_owned()),
            menu_for: Some("always_accept_thread".to_owned()),
            icon: Some("shield-off".to_owned()),
            ..action(
                "always_accept",
                "Auto Accept for All Threads",
                DecisionActionStyle::Secondary,
            )
        },
    ]
}

fn action(id: &str, label: &str, style: DecisionActionStyle) -> DecisionAction {
    DecisionAction {
        id: id.to_owned(),
        label: label.to_owned(),
        icon: None,
        style,
        accepted: true,
        description: None,
        menu_for: None,
        ui_action: None,
    }
}

pub(crate) fn parse_action(action_id: Option<&str>) -> Result<Decision, HostError> {
    match action_id {
        Some("accept") => Ok(Decision::Accept),
        Some("always_accept_thread") => Ok(Decision::Thread),
        Some("always_accept") => Ok(Decision::Always),
        Some("reject") => Ok(Decision::Reject),
        _ => Err(HostError::new(
            "invalid_argument",
            "Unknown GitHub decision action.",
        )),
    }
}

pub(crate) fn failed_response(message: &str) -> DecisionHandlerRes {
    DecisionHandlerRes {
        status: Some(DecisionStatus::Failed),
        ok: false,
        summary: message.to_owned(),
        output: message.to_owned(),
        data: json!({ "ok": false }),
    }
}

pub(crate) fn handler_response(action: Decision, result: InvokeToolRes) -> DecisionHandlerRes {
    let status = match action {
        Decision::Reject => DecisionStatus::Rejected,
        Decision::Accept | Decision::Thread | Decision::Always if result.ok => {
            DecisionStatus::Resolved
        }
        Decision::Accept | Decision::Thread | Decision::Always => DecisionStatus::Failed,
    };
    DecisionHandlerRes {
        status: Some(status),
        ok: result.ok,
        summary: result.summary,
        output: result.output,
        data: json!({ "ok": result.ok }),
    }
}

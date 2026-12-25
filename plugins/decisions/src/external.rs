use nacho_contracts::decision::{
    CreateDecisionReq, DecisionKind, DecisionRecord, DecisionRequest, DecisionStatus,
};
use serde_json::{Value, json};

use crate::host::{Host, HostError, decode};
use crate::{ask, resolve};

pub(crate) fn is_external(record: &DecisionRecord) -> bool {
    record.id.starts_with("external-")
        && record.request.plugin_id.as_deref() == Some(crate::manifest::ID)
        && record.request.handler.is_none()
}

pub(crate) async fn dispatch(host: &impl Host, input: Value) -> Result<Value, HostError> {
    let session = input["session_id"].as_str().unwrap_or_default();
    let params = &input["params"];
    let nonce = params["request_id"].as_str().unwrap_or_default();
    if session.is_empty() || nonce.is_empty() {
        return Err(HostError::new(
            "invalid_argument",
            "Missing decision identity",
        ));
    }
    let id = format!("external-{nonce}");
    let action = params["action"].as_str().unwrap_or_default();
    let mut record = match resolve::load_record(host, &id).await? {
        Some(record) if record.request.session_id == session => record,
        None if action == "create" => create(host, session, id, &params["dialog"]).await?,
        _ => {
            return Err(HostError::new(
                "request_not_found",
                "No matching external decision.",
            ));
        }
    };
    if matches!(action, "cancel" | "decline") && record.status == DecisionStatus::Pending {
        let old = record.clone();
        record.status = if action == "decline" {
            DecisionStatus::Rejected
        } else {
            DecisionStatus::Cancelled
        };
        resolve::save_update(host, &old, &record).await?;
        resolve::emit_record_updated(host, &record).await;
    }
    let result = record.result.as_ref();
    Ok(json!({
        "status": record.status,
        "action_id": result.and_then(|r| r.action_id.as_deref()),
        "answers": result.map(|r| &r.answers),
    }))
}

async fn create(
    host: &impl Host,
    session: &str,
    id: String,
    dialog: &Value,
) -> Result<DecisionRecord, HostError> {
    let mut kind: DecisionKind = decode(dialog["kind"].clone())?;
    if let DecisionKind::Approval { actions } = &mut kind {
        for action in actions {
            action.ui_action = None;
        }
    }
    let (root_session_id, thread_title) = ask::session_display(host, session).await;
    let request = DecisionRequest {
        session_id: session.to_owned(),
        root_session_id,
        thread_title,
        plugin_id: Some(crate::manifest::ID.to_owned()),
        icon: None,
        title: dialog["title"]
            .as_str()
            .unwrap_or("Agent request")
            .to_owned(),
        summary: dialog["summary"].as_str().unwrap_or_default().to_owned(),
        detail: dialog["detail"].as_str().unwrap_or_default().to_owned(),
        review: Vec::new(),
        inbox_label: None,
        warning: None,
        kind,
        handler: Default::default(),
        tool: None,
        ttl_ms: None,
    };
    resolve::create_record(
        host,
        CreateDecisionReq {
            id: Some(id),
            request,
        },
    )
    .await
}

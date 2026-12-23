use crate::{Client, Error, INVALID_RESPONSE, Result, http};
use nacho_contracts::{
    decision::{
        DecisionKind, DecisionRecord, DecisionStatus, ListDecisionsReq, ListDecisionsRes,
        ResolveDecisionReq,
    },
    services,
    ui::{UiActionReq, UiActionRes},
};
use reqwest::Method;

fn valid_id(value: &str) -> bool {
    (1..=256).contains(&value.len())
        && !value
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '/' | '\\' | '?' | '#'))
}

fn actionable(id: &str, record: &mut DecisionRecord) -> bool {
    let request = &mut record.request;
    let root = if request.root_session_id.is_empty() {
        &request.session_id
    } else {
        &request.root_session_id
    };
    if record.status != DecisionStatus::Pending || root != id || !valid_id(&record.id) {
        return false;
    }
    let DecisionKind::Approval { actions } = &mut request.kind else {
        return false;
    };
    request.handler = Default::default();
    actions.retain(|action| action.ui_action.is_none() && !action.id.trim().is_empty());
    !actions.is_empty()
}

impl Client {
    pub async fn approvals(&self, id: &str) -> Result<Vec<DecisionRecord>> {
        let input = ListDecisionsReq {
            session_id: Some(id.into()),
            include_resolved: false,
        };
        let mut result: ListDecisionsRes = self
            .service(id, services::DECISIONS, "list", &input)
            .await?;
        result.decisions.retain_mut(|record| actionable(id, record));
        Ok(result.decisions)
    }

    pub async fn resolve_approval(
        &self,
        id: &str,
        decision_id: &str,
        action_id: &str,
    ) -> Result<()> {
        if !valid_id(decision_id) || action_id.trim().is_empty() {
            return Err(Error("Invalid approval action."));
        }
        let resolve = ResolveDecisionReq {
            request_id: decision_id.into(),
            action_id: Some(action_id.into()),
            answers: vec![],
        };
        let action = UiActionReq {
            surface_id: String::new(),
            plugin_id: "nacho.decisions".into(),
            service: services::DECISIONS.into(),
            action_id: "resolve".into(),
            payload: serde_json::to_value(resolve).map_err(|_| INVALID_RESPONSE)?,
        };
        let request = self.session(Method::POST, id, &["ui", "action"])?;
        let result: UiActionRes = http::json(request.json(&action)).await?;
        if !result.ok {
            return Err(Error(
                "Could not resolve approval. Refresh to check its status.",
            ));
        }
        if result.data["id"] != decision_id {
            return Err(INVALID_RESPONSE);
        }
        Ok(())
    }
}

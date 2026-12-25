use super::{AcpConnection, Result};
use nacho_contracts::decision::{
    DecisionAction, DecisionInput, DecisionKind, DecisionOption, DecisionRecord, DecisionStatus,
    DecisionStep, ListDecisionsRes,
};
use nacho_contracts::services;
use serde_json::{Value, json};
use std::collections::HashSet;

impl AcpConnection {
    pub(super) async fn decisions(&self, session: &str, suspended: bool) -> Result<()> {
        let params = json!({"session_id":session});
        let Ok(list) = self.rpc.call(services::DECISIONS, "list", params).await else {
            return Ok(());
        };
        let list: ListDecisionsRes =
            serde_json::from_value(list).map_err(crate::invalid_downstream)?;
        let mut keep = HashSet::new();
        let Some(generation) = self.state().active.get(session).map(|a| a.generation) else {
            return Ok(());
        };
        let forms = self
            .state()
            .capabilities
            .as_ref()
            .is_some_and(|caps| caps["elicitation"]["form"].is_object());
        for decision in list.decisions {
            if decision.status != DecisionStatus::Pending || decision.request.session_id != session
            {
                continue;
            }
            if !suspended
                && decision
                    .request
                    .tool
                    .as_ref()
                    .is_some_and(|tool| !tool.external)
            {
                continue;
            }
            let id = format!("decision/{generation}/{}", decision.id);
            keep.insert(id.clone());
            if self.offered(session, &id) {
                continue;
            }
            if let Some(wire) = request(&id, &decision, forms) {
                if self.reserve(id, decision) {
                    self.send(wire).await?;
                }
            } else if !forms && matches!(decision.request.kind, DecisionKind::Questionnaire { .. })
            {
                self.dismiss(&decision, "cancel").await;
            }
        }
        self.retire(session, &keep).await
    }

    fn offered(&self, session: &str, id: &str) -> bool {
        let state = self.state();
        state.pending.contains_key(id)
            || state
                .active
                .get(session)
                .is_some_and(|a| a.answered.contains(id))
    }

    async fn dismiss(&self, record: &DecisionRecord, action: &str) -> bool {
        if record.request.tool.is_some()
            && matches!(record.request.kind, DecisionKind::Questionnaire { .. })
        {
            let params = json!({"request_id":record.id,"action_id":action});
            return self
                .rpc
                .call(services::DECISIONS, "resolve", params)
                .await
                .is_ok();
        }
        let Some(nonce) = record.id.strip_prefix("external-") else {
            return false;
        };
        let params = json!({"session_id":record.request.session_id,
            "params":{"request_id":nonce,"action":action}});
        self.rpc
            .call(services::DECISIONS, "external", params)
            .await
            .is_ok()
    }

    pub(super) async fn retire(&self, session: &str, keep: &HashSet<String>) -> Result<()> {
        let mut withdrawn = Vec::new();
        self.state().pending.retain(|id, record| {
            if record.request.session_id == session && !keep.contains(id) {
                withdrawn.push(id.clone());
                return false;
            }
            true
        });
        for id in withdrawn {
            self.send(
                json!({"jsonrpc":"2.0","method":"$/cancel_request","params":{"requestId":id}}),
            )
            .await?;
        }
        Ok(())
    }

    fn reserve(&self, id: String, record: DecisionRecord) -> bool {
        let mut state = self.state();
        if !state.input_closed {
            state.pending.insert(id, record);
            return true;
        }
        if let Some(signal) = state
            .active
            .get_mut(&record.request.session_id)
            .and_then(|a| a.cancel.take())
        {
            let _ = signal.send(());
        }
        false
    }

    pub(super) fn claim(&self, id: &Value) -> Option<(DecisionRecord, u64)> {
        let id = id.as_str()?;
        let mut state = self.state();
        let record = state.pending.remove(id)?;
        let active = state.active.get_mut(&record.request.session_id)?;
        active.answered.insert(id.to_owned());
        Some((record, active.generation))
    }

    pub(super) async fn answer(&self, message: &Value, record: DecisionRecord, generation: u64) {
        let result = &message["result"];
        if let Some(params) = resolution(&record, result) {
            if self
                .rpc
                .call(services::DECISIONS, "resolve", params)
                .await
                .is_ok()
            {
                return;
            }
        } else {
            let action = if result["action"] == "decline" {
                "decline"
            } else {
                "cancel"
            };
            if self.dismiss(&record, action).await {
                return;
            }
        }
        let mut state = self.state();
        if let Some(active) = state.active.get_mut(&record.request.session_id)
            && active.generation == generation
            && let Some(signal) = active.cancel.take()
        {
            let _ = signal.send(());
        }
    }
}

fn request(id: &str, record: &DecisionRecord, forms: bool) -> Option<Value> {
    let r = &record.request;
    let mut params = json!({"sessionId":r.session_id});
    let method = match &r.kind {
        DecisionKind::Approval { actions } => {
            let mut options = actions
                .iter()
                .filter(|a| a.ui_action.is_none())
                .map(permission)
                .collect::<Vec<_>>();
            options.sort_by_key(|o| o["kind"] != "allow_always");
            if options.is_empty() {
                return None;
            }
            let call = r
                .tool
                .as_ref()
                .map(|t| &t.call_id)
                .filter(|s| !s.is_empty())
                .unwrap_or(&record.id);
            params["toolCall"] = json!({"toolCallId":call,"title":if r.summary.is_empty(){&r.title}else{&r.summary},
                "status":"pending","rawInput":r.detail});
            params["options"] = Value::Array(options);
            "session/request_permission"
        }
        DecisionKind::Questionnaire { steps, .. } if forms => {
            params["mode"] = json!("form");
            params["message"] = json!(r.title);
            params["requestedSchema"] = schema(steps);
            "elicitation/create"
        }
        _ => return None,
    };
    Some(json!({"jsonrpc":"2.0","method":method,"id":id,"params":params}))
}

fn permission(a: &DecisionAction) -> Value {
    let always = matches!(
        a.id.as_str(),
        "always"
            | "session"
            | "always_accept"
            | "always_accept_thread"
            | "allow_always"
            | "reject_always"
    );
    let kind = match (a.accepted, always) {
        (true, true) => "allow_always",
        (true, false) => "allow_once",
        (false, true) => "reject_always",
        (false, false) => "reject_once",
    };
    json!({"kind":kind,"name":a.label,"optionId":a.id})
}

fn choices(options: &[DecisionOption]) -> Vec<Value> {
    options
        .iter()
        .map(|o| json!({"const":o.id,"title":o.label,"description":o.description}))
        .collect()
}

fn open_choice_description(description: &str, options: &[DecisionOption]) -> String {
    let labels = options
        .iter()
        .map(|o| o.label.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    format!("{description}\nChoose a suggestion or enter your own answer: {labels}")
        .trim()
        .to_owned()
}

fn schema(steps: &[DecisionStep]) -> Value {
    let mut required = Vec::new();
    let mut properties = json!({});
    for step in steps {
        let mut description = step.description.clone();
        let (mut prop, needed) = match &step.input {
            DecisionInput::SingleChoice {
                options,
                allow_text: true,
            } => {
                description = open_choice_description(&description, options);
                (json!({"type":"string"}), true)
            }
            DecisionInput::SingleChoice { options, .. } => {
                (json!({"type":"string","oneOf":choices(options)}), true)
            }
            DecisionInput::MultiChoice {
                options,
                required,
                min,
                max,
            } => {
                let mut field = json!({"type":"array","items":{"anyOf":choices(options)}});
                if let Some(min) = min {
                    field["minItems"] = json!(min);
                }
                if let Some(max) = max {
                    field["maxItems"] = json!(max);
                }
                (field, *required)
            }
            DecisionInput::Text {
                required,
                max_length,
                default_value,
                ..
            } => {
                let mut field = json!({"type":"string"});
                if let Some(limit) = max_length {
                    field["maxLength"] = json!(limit);
                }
                if let Some(default) = default_value {
                    field["default"] = json!(default);
                }
                (field, *required)
            }
        };
        prop["title"] = json!(step.title);
        prop["description"] = json!(description);
        properties[&step.id] = prop;
        if needed {
            required.push(&step.id);
        }
    }
    json!({"type":"object","properties":properties,"required":required})
}

fn resolution(record: &DecisionRecord, result: &Value) -> Option<Value> {
    let mut request = json!({"request_id":record.id});
    match &record.request.kind {
        DecisionKind::Approval { actions } if result["outcome"]["outcome"] == "selected" => {
            let id = result["outcome"]["optionId"].as_str()?;
            if !actions.iter().any(|a| a.id == id && a.ui_action.is_none()) {
                return None;
            }
            request["action_id"] = json!(id);
        }
        DecisionKind::Questionnaire { steps, .. } if result["action"] == "accept" => {
            let answers = steps
                .iter()
                .map(|step| {
                    let value = &result["content"][&step.id];
                    let mut answer = json!({"step_id":step.id});
                    match &step.input {
                        DecisionInput::Text { .. } => answer["text"] = value.clone(),
                        DecisionInput::SingleChoice {
                            options,
                            allow_text: true,
                        } => {
                            let option = options
                                .iter()
                                .find(|o| value == &o.id)
                                .or_else(|| options.iter().find(|o| value == &o.label));
                            if let Some(option) = option {
                                answer["selected"] = json!([option.id]);
                            } else {
                                answer["text"] = value.clone();
                            }
                        }
                        DecisionInput::SingleChoice { .. } => answer["selected"] = json!([value]),
                        DecisionInput::MultiChoice { .. } if value.is_array() => {
                            answer["selected"] = value.clone()
                        }
                        _ => {}
                    }
                    answer
                })
                .collect();
            request["answers"] = Value::Array(answers);
        }
        _ => return None,
    }
    Some(request)
}

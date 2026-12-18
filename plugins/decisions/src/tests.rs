#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::sync::Mutex;

use nacho_contracts::decision::{
    CreateDecisionReq, DecisionAction, DecisionActionStyle, DecisionHandler, DecisionHandlerReq,
    DecisionHandlerRes, DecisionKind, DecisionRequest, DecisionStatus, DecisionToolBinding,
    ListDecisionsReq, ResolveDecisionReq,
};
use nacho_contracts::services;
use nacho_contracts::storage::{
    KvComparePutReq, KvDeleteReq, KvEntry, KvGetReq, KvGetRes, KvListReq, KvListRes, KvPutReq,
};
use nacho_contracts::tools::{InvokeToolReq, InvokeToolRes, ToolInvocation};
use nacho_contracts::ui::UiActionReq;
use serde_json::{Value, json};

use crate::api;
use crate::host::{Host, HostError, HostFuture};

struct DecisionHost {
    kv: Mutex<BTreeMap<(String, String), Value>>,
    selected: Mutex<Option<String>>,
    loop_resolutions: Mutex<Vec<Value>>,
    sent_threads: Mutex<Vec<String>>,
    handler_calls: Mutex<Vec<DecisionHandlerReq>>,
    fail_delivery: Mutex<bool>,
    decision_actions: Mutex<Vec<Value>>,
    fail_decision_action: Mutex<bool>,
}

impl Default for DecisionHost {
    fn default() -> Self {
        Self {
            kv: Mutex::new(BTreeMap::new()),
            selected: Mutex::new(Some("s1".to_owned())),
            loop_resolutions: Mutex::new(Vec::new()),
            sent_threads: Mutex::new(Vec::new()),
            handler_calls: Mutex::new(Vec::new()),
            fail_delivery: Mutex::new(false),
            decision_actions: Mutex::new(Vec::new()),
            fail_decision_action: Mutex::new(false),
        }
    }
}

impl DecisionHost {
    fn handle_storage(&self, method: &str, input: Value) -> Result<Value, HostError> {
        match method {
            "kv_get" => {
                let req: KvGetReq = serde_json::from_value(input).unwrap();
                let value = self
                    .kv
                    .lock()
                    .unwrap()
                    .get(&(req.namespace, req.key))
                    .cloned();
                Ok(serde_json::to_value(KvGetRes { value }).unwrap())
            }
            "kv_put" => {
                let req: KvPutReq = serde_json::from_value(input).unwrap();
                self.kv
                    .lock()
                    .unwrap()
                    .insert((req.namespace, req.key), req.value);
                Ok(Value::Null)
            }
            "kv_delete" => {
                let req: KvDeleteReq = serde_json::from_value(input).unwrap();
                self.kv.lock().unwrap().remove(&(req.namespace, req.key));
                Ok(Value::Null)
            }
            "kv_list" => {
                let req: KvListReq = serde_json::from_value(input).unwrap();
                let entries = self
                    .kv
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|((ns, key), _)| ns == &req.namespace && key.starts_with(&req.prefix))
                    .map(|((_, key), value)| KvEntry {
                        key: key.clone(),
                        value: value.clone(),
                    })
                    .collect();
                Ok(serde_json::to_value(KvListRes { entries }).unwrap())
            }
            "kv_compare_put" => {
                let req: KvComparePutReq = serde_json::from_value(input).unwrap();
                let mut guard = self.kv.lock().unwrap();
                let current = guard
                    .get(&(req.write.namespace.clone(), req.write.key.clone()))
                    .cloned();
                if current != req.expected {
                    return Ok(Value::Bool(false));
                }
                guard.insert((req.write.namespace, req.write.key), req.write.value);
                Ok(Value::Bool(true))
            }
            _ => Err(HostError::new("unknown_method", method)),
        }
    }

    fn handle_call(&self, service: &str, method: &str, input: Value) -> Result<Value, HostError> {
        match service {
            services::STORAGE => self.handle_storage(method, input),
            "service.ui.shell" if method == "get_state" => Ok(json!({
                "selected_session_id": self.selected.lock().unwrap().clone()
            })),
            services::TOOLS | "service.ui.shell" => Ok(Value::Null),
            services::RUNTIMES if method == "decision_action" => {
                if *self.fail_decision_action.lock().unwrap() {
                    return Err(HostError::new("runtime_unavailable", "cloud runtime offline"));
                }
                self.decision_actions.lock().unwrap().push(input);
                Ok(json!({
                    "ok": true,
                    "message": "Answered in Cloud",
                    "data": {"status": "resolved"}
                }))
            }
            services::SESSION if method == "get_session" => Ok(json!({
                "session": {
                    "id": "s1",
                    "title": "Demo thread",
                    "title_source": "seed",
                    "parent_session_id": null,
                    "forked_from_seq": null,
                    "kind": "thread",
                    "archived": false
                }
            })),
            services::LOOP if method == "resolve_tool_approval" => {
                if *self.fail_delivery.lock().unwrap() {
                    return Err(HostError::new("delivery_failed", "loop unavailable"));
                }
                self.loop_resolutions.lock().unwrap().push(input);
                Ok(json!({}))
            }
            services::ORCHESTRATION if method == "send_to_thread" => {
                if *self.fail_delivery.lock().unwrap() {
                    return Err(HostError::new("delivery_failed", "thread unavailable"));
                }
                self.sent_threads
                    .lock()
                    .unwrap()
                    .push(input["message"].as_str().unwrap_or_default().to_owned());
                Ok(json!({"dispatched": true}))
            }
            "test.handler" if method == "resolve" => {
                let request: DecisionHandlerReq = serde_json::from_value(input).unwrap();
                self.handler_calls.lock().unwrap().push(request);
                Ok(json!(DecisionHandlerRes {
                    status: Some(DecisionStatus::Resolved),
                    ok: true,
                    summary: "Opened PR #1".to_owned(),
                    output: "done".to_owned(),
                    data: json!({"number": 1})
                }))
            }
            _ => Err(HostError::new("service_not_found", service)),
        }
    }
}

impl Host for DecisionHost {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        let out = self.handle_call(service, method, input);
        Box::pin(async move { out })
    }

    fn emit<'a>(
        &'a self,
        _topic: &'a str,
        _data: Value,
    ) -> HostFuture<'a, Result<(), HostError>> {
        Box::pin(async { Ok(()) })
    }
}

fn run<F: std::future::Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(future)
}

fn invoke(host: &DecisionHost, session: &str, tool_name: &str, arguments: Value) -> InvokeToolRes {
    invoke_with_call_id(host, session, tool_name, arguments, "call-ask")
}

fn invoke_with_call_id(
    host: &DecisionHost,
    session: &str,
    tool_name: &str,
    arguments: Value,
    call_id: &str,
) -> InvokeToolRes {
    let request = InvokeToolReq {
        session_id: session.to_owned(),
        tool_name: tool_name.to_owned(),
        arguments,
        invocation: Some(ToolInvocation {
            turn_id: Some(7),
            call_id: Some(call_id.to_owned()),
            external: false,
        }),
    };
    let value = run(api::dispatch(
        host,
        services::DECISIONS,
        "invoke_tool",
        json!(request),
    ))
    .unwrap();
    serde_json::from_value(value).unwrap()
}

fn ui_action(host: &DecisionHost, action_id: &str, payload: Value) -> Value {
    let request = UiActionReq {
        surface_id: "decision-test".to_owned(),
        plugin_id: "nacho.decisions".to_owned(),
        service: services::DECISIONS.to_owned(),
        action_id: action_id.to_owned(),
        payload,
    };
    run(api::dispatch(
        host,
        services::DECISIONS,
        "ui_action",
        json!(request),
    ))
    .unwrap()
}

fn render(host: &DecisionHost, slot: &str) -> Value {
    run(api::dispatch(
        host,
        services::DECISIONS,
        "render_ui",
        json!({"slot": slot}),
    ))
    .unwrap()
}

fn ask_args() -> Value {
    json!({
        "title": "Release checklist",
        "summary": "A few choices before I cut the beta.",
        "submit_label": "Send answers",
        "steps": [
            {
                "id": "scope",
                "title": "Which platform should ship first?",
                "description": "Pick one.",
                "input": {
                    "type": "single_choice",
                    "options": [
                        {"id": "mac", "label": "macOS"},
                        {"id": "linux", "label": "Linux", "description": "AppImage and deb"}
                    ]
                }
            },
            {
                "id": "targets",
                "title": "Which artifacts do you want?",
                "input": {
                    "type": "multi_choice",
                    "min": 1,
                    "max": 2,
                    "options": [
                        {"id": "dmg", "label": "DMG"},
                        {"id": "appimage", "label": "AppImage"},
                        {"id": "deb", "label": "Deb"}
                    ]
                }
            },
            {
                "id": "notes",
                "title": "Release notes tone",
                "input": {
                    "type": "text",
                    "placeholder": "One line",
                    "required": true,
                    "max_length": 120
                }
            }
        ]
    })
}

fn list_decisions(host: &DecisionHost, session: Option<&str>, include_resolved: bool) -> Value {
    run(api::dispatch(
        host,
        services::DECISIONS,
        "list",
        json!(ListDecisionsReq {
            session_id: session.map(str::to_owned),
            include_resolved,
        }),
    ))
    .unwrap()
}

fn select(host: &DecisionHost, request_id: &str, step_id: &str, option_id: &str) -> Value {
    ui_action(
        host,
        "select_option",
        json!({"request_id": request_id, "step_id": step_id, "option_id": option_id}),
    )
}

fn next(host: &DecisionHost, request_id: &str, step_id: &str, fields: Value) -> Value {
    ui_action(
        host,
        "next_step",
        json!({"request_id": request_id, "step_id": step_id, "fields": fields}),
    )
}

fn approval_request(
    id: &str,
    warning: Option<&str>,
    handler: DecisionHandler,
    tool: Option<DecisionToolBinding>,
    actions: Vec<DecisionAction>,
) -> Value {
    json!(CreateDecisionReq {
        id: Some(id.to_owned()),
        request: DecisionRequest {
            session_id: "s1".to_owned(),
            root_session_id: "s1".to_owned(),
            thread_title: Some("Demo thread".to_owned()),
            plugin_id: Some("test.plugin".to_owned()),
            icon: Some("git-branch".to_owned()),
            title: "Ship it?".to_owned(),
            summary: "Open a pull request".to_owned(),
            detail: "Pinned revisions".to_owned(),
            review: Vec::new(),
            inbox_label: None,
            warning: warning.map(str::to_owned),
            kind: DecisionKind::Approval { actions },
            handler,
            tool,
            ttl_ms: None,
        }
    })
}

fn action(id: &str, label: &str, style: DecisionActionStyle, accepted: bool) -> DecisionAction {
    DecisionAction {
        id: id.to_owned(),
        label: label.to_owned(),
        icon: None,
        style,
        accepted,
        description: None,
        menu_for: None,
        ui_action: None,
    }
}

#[test]
fn ask_user_questionnaire_renders_first_step_and_advances() {
    let host = DecisionHost::default();
    let pending = invoke(&host, "s1", "ask_user", ask_args());
    assert!(!pending.ok);
    let request_id = pending.pending.expect("pending question").request_id;
    let sidebar = render(&host, "sidebar_top").to_string();
    assert!(sidebar.contains("For you"));
    assert!(sidebar.contains(r#""label":"1""#));
    assert!(sidebar.contains(&format!("decision-pending-{request_id}")));
    let card = render(&host, "composer_top").to_string();
    assert!(card.contains("Release checklist"));
    assert!(card.contains("Which platform should ship first?"));
    assert!(card.contains("Step 1 of 3"));
    assert_eq!(select(&host, &request_id, "scope", "mac")["ok"], true);
    let moved = next(&host, &request_id, "scope", json!({}));
    assert_eq!(moved["ok"], true);
    let card = render(&host, "composer_top").to_string();
    assert!(card.contains("Which artifacts do you want?"));
    assert!(card.contains("Step 2 of 3"));
}

#[test]
fn ask_user_questionnaire_validates_multi_choice_and_text() {
    let host = DecisionHost::default();
    let pending = invoke(&host, "s1", "ask_user", ask_args());
    let request_id = pending.pending.expect("pending question").request_id;
    select(&host, &request_id, "scope", "linux");
    next(&host, &request_id, "scope", json!({}));
    assert_eq!(select(&host, &request_id, "targets", "dmg")["ok"], true);
    assert_eq!(
        select(&host, &request_id, "targets", "appimage")["ok"],
        true
    );
    let too_many = select(&host, &request_id, "targets", "deb");
    assert_eq!(too_many["ok"], false);
    assert_eq!(next(&host, &request_id, "targets", json!({}))["ok"], true);
    let missing = next(&host, &request_id, "notes", json!({}));
    assert_eq!(missing["ok"], false);
    let field_id = format!("decision-{request_id}-notes");
    let done = next(
        &host,
        &request_id,
        "notes",
        json!({ field_id: "Friendly and short" }),
    );
    assert_eq!(done["ok"], true, "{done}");
    assert_eq!(done["message"], "Answers sent");
}

#[test]
fn ask_user_questionnaire_resolves_tool_with_answers() {
    let host = DecisionHost::default();
    let pending = invoke(&host, "s1", "ask_user", ask_args());
    let request_id = pending.pending.expect("pending question").request_id;
    select(&host, &request_id, "scope", "mac");
    next(&host, &request_id, "scope", json!({}));
    select(&host, &request_id, "targets", "dmg");
    select(&host, &request_id, "targets", "appimage");
    next(&host, &request_id, "targets", json!({}));
    let field_id = format!("decision-{request_id}-notes");
    next(
        &host,
        &request_id,
        "notes",
        json!({ field_id: "Friendly and short" }),
    );
    assert_eq!(render(&host, "sidebar_top"), Value::Null);
    assert_eq!(render(&host, "composer_top"), Value::Null);
    let resolved = list_decisions(&host, Some("s1"), true);
    let record = &resolved["decisions"][0];
    assert_eq!(record["status"], "resolved");
    assert_eq!(record["answers"].as_array().unwrap().len(), 3);
    let resolutions = host.loop_resolutions.lock().unwrap().clone();
    assert_eq!(resolutions.len(), 1);
    assert_eq!(resolutions[0]["call_id"], "call-ask");
    assert_eq!(resolutions[0]["result"]["ok"], true);
    let output = resolutions[0]["result"]["output"].as_str().unwrap();
    assert!(output.contains("Friendly and short"));
    assert!(output.contains("dmg, appimage"));
}

#[test]
fn approval_handler_runs_once_and_updates_status() {
    let host = DecisionHost::default();
    let actions = vec![
        action("reject", "Reject", DecisionActionStyle::Ghost, false),
        action("accept", "Accept", DecisionActionStyle::Primary, true),
    ];
    let handler = DecisionHandler {
        service: Some("test.handler".to_owned()),
        method: "resolve".to_owned(),
    };
    let decision = run(api::dispatch(
        &host,
        services::DECISIONS,
        "create",
        approval_request("dec-approval", None, handler, None, actions),
    ))
    .unwrap();
    assert_eq!(decision["status"], "pending");
    let card = render(&host, "composer_top").to_string();
    assert!(card.contains("Ship it?"));
    assert!(card.contains("Accept"));
    let resolved = ui_action(
        &host,
        "resolve",
        json!({"request_id": "dec-approval", "action_id": "accept"}),
    );
    assert_eq!(resolved["ok"], true, "{resolved}");
    assert_eq!(resolved["message"], "Opened PR #1");
    assert_eq!(host.handler_calls.lock().unwrap().len(), 1);
    let second = ui_action(
        &host,
        "resolve",
        json!({"request_id": "dec-approval", "action_id": "accept"}),
    );
    assert_eq!(second["ok"], false);
    assert_eq!(host.handler_calls.lock().unwrap().len(), 1);
    assert_eq!(render(&host, "composer_top"), Value::Null);
    let resolved = list_decisions(&host, None, true);
    assert_eq!(resolved["decisions"][0]["status"], "resolved");
}

#[test]
fn direct_approval_resolves_tool_binding_and_blocked_actions_render() {
    let host = DecisionHost::default();
    let actions = vec![
        action("reject", "Reject", DecisionActionStyle::Ghost, false),
        action("deny", "Cancel", DecisionActionStyle::Secondary, false),
    ];
    let tool = Some(DecisionToolBinding {
        session_id: "s1".to_owned(),
        call_id: "call-approval".to_owned(),
        turn_id: Some(1),
        external: false,
    });
    run(api::dispatch(
        &host,
        services::DECISIONS,
        "create",
        approval_request(
            "dec-direct",
            Some("Connect a write-capable account."),
            DecisionHandler::default(),
            tool,
            actions,
        ),
    ))
    .unwrap();
    let card = render(&host, "composer_top").to_string();
    assert!(card.contains("Connect a write-capable account."));
    assert!(card.contains("Reject"));
    let resolved = ui_action(
        &host,
        "resolve",
        json!({"request_id": "dec-direct", "action_id": "deny"}),
    );
    assert_eq!(resolved["ok"], true);
    assert_eq!(resolved["data"]["status"], "rejected");
    let resolutions = host.loop_resolutions.lock().unwrap().clone();
    assert_eq!(resolutions.len(), 1);
    assert_eq!(resolutions[0]["result"]["ok"], false);
}

#[test]
fn expired_decisions_are_hidden_and_cannot_be_answered() {
    let host = DecisionHost::default();
    let pending = invoke(&host, "s1", "ask_user", ask_args());
    let request_id = pending.pending.expect("pending question").request_id;
    let record = run(api::dispatch(
        &host,
        services::DECISIONS,
        "get",
        json!({"id": request_id}),
    ))
    .unwrap();
    let mut expired = record["decision"].clone();
    expired["expires_at_ms"] = json!(1);
    host.kv.lock().unwrap().insert(
        (
            "decisions".to_owned(),
            crate::store::record_key(&request_id),
        ),
        expired,
    );
    assert_eq!(
        list_decisions(&host, None, false)["decisions"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    let expired_action = select(&host, &request_id, "scope", "mac");
    assert_eq!(expired_action["ok"], false);
    assert!(
        expired_action["message"]
            .as_str()
            .unwrap()
            .contains("expired")
    );
}

#[test]
fn service_resolve_accepts_questionnaire_answers() {
    let host = DecisionHost::default();
    let pending = invoke(&host, "s1", "ask_user", ask_args());
    let request_id = pending.pending.expect("pending question").request_id;
    let answer = |step: &str, selected: Vec<&str>, text: Option<&str>| {
        nacho_contracts::decision::DecisionStepAnswer {
            step_id: step.to_owned(),
            selected: selected.into_iter().map(str::to_owned).collect(),
            text: text.map(str::to_owned),
        }
    };
    let resolved = run(api::dispatch(
        &host,
        services::DECISIONS,
        "resolve",
        json!(ResolveDecisionReq {
            request_id,
            action_id: None,
            answers: vec![
                answer("scope", vec!["linux"], None),
                answer("targets", vec!["deb"], None),
                answer("notes", vec![], Some("Short")),
            ]
        }),
    ))
    .unwrap();
    assert_eq!(resolved["status"], "resolved");
    assert_eq!(resolved["result"]["ok"], true);
}

#[test]
fn select_option_step_mismatch_is_rejected() {
    let host = DecisionHost::default();
    let pending = invoke(&host, "s1", "ask_user", ask_args());
    let request_id = pending.pending.expect("pending question").request_id;
    let response = select(&host, &request_id, "targets", "dmg");
    assert_eq!(response["ok"], false);
    assert!(
        response["message"]
            .as_str()
            .unwrap()
            .contains("different step")
    );
}

#[test]
fn inbox_keeps_all_pending_requests_and_legacy_review_text() {
    let host = DecisionHost::default();
    for i in 0..5 {
        let create = approval_request(
            &format!("row-{i}"),
            None,
            DecisionHandler::default(),
            None,
            vec![action(
                "reject",
                "Reject",
                DecisionActionStyle::Ghost,
                false,
            )],
        );
        assert!(create["request"].get("review").is_none());
        assert!(create["request"].get("inbox_label").is_none());
        run(api::dispatch(&host, services::DECISIONS, "create", create)).unwrap();
    }
    let sidebar = render(&host, "sidebar_top").to_string();
    assert!(sidebar.contains(r#""label":"5""#));
    for i in 0..5 {
        assert!(sidebar.contains(&format!("decision-pending-row-{i}")));
    }
    assert!(
        render(&host, "composer_top")
            .to_string()
            .contains("Pinned revisions")
    );
    *host.selected.lock().unwrap() = None;
    assert_eq!(render(&host, "composer_top"), Value::Null);
}

#[test]
fn revisiting_a_question_keeps_drafts_and_rejects_stale_navigation() {
    let host = DecisionHost::default();
    let pending = invoke(&host, "s1", "ask_user", ask_args());
    let id = pending.pending.unwrap().request_id;
    let back = |step| {
        ui_action(
            &host,
            "previous_step",
            json!({"request_id": id, "step_id": step}),
        )
    };
    assert_eq!(back("scope")["ok"], false);
    select(&host, &id, "scope", "mac");
    next(&host, &id, "scope", json!({}));
    select(&host, &id, "targets", "dmg");
    select(&host, &id, "targets", "appimage");
    assert_eq!(back("targets")["ok"], true);
    assert_eq!(back("targets")["ok"], false);
    assert!(
        render(&host, "composer_top")
            .to_string()
            .contains("circle-dot")
    );
    next(&host, &id, "scope", json!({}));
    let card = render(&host, "composer_top").to_string();
    assert!(card.contains("2 selected"));
    assert!(card.contains("square-check"));
    assert!(!card.contains(&format!("decision-option-{id}-targets-deb")));
    assert!(host.loop_resolutions.lock().unwrap().is_empty());
}

#[test]
fn text_submit_validates_field_and_step_before_resuming_once() {
    let host = DecisionHost::default();
    let pending = invoke(&host, "s1", "ask_user", ask_args());
    let id = pending.pending.unwrap().request_id;
    let action = format!("submit_text:{id}");
    let field = format!("decision-{id}-notes");
    let answer = json!({"field_id": field, "text": "Friendly"});
    assert_eq!(ui_action(&host, &action, answer.clone())["ok"], false);
    select(&host, &id, "scope", "linux");
    next(&host, &id, "scope", json!({}));
    select(&host, &id, "targets", "deb");
    next(&host, &id, "targets", json!({}));
    let invalid = ui_action(&host, &action, json!({"fields": { &field: " " }}));
    assert_eq!(invalid["ok"], false);
    assert_eq!(invalid["data"]["invalid_field"], field);
    let wrong = json!({"field_id": "another-field", "text": "Friendly"});
    assert_eq!(ui_action(&host, &action, wrong)["ok"], false);
    assert_eq!(ui_action(&host, &action, answer.clone())["ok"], true);
    assert_eq!(ui_action(&host, &action, answer)["ok"], false);
    assert_eq!(host.loop_resolutions.lock().unwrap().len(), 1);
}

#[test]
fn delivery_failure_marks_failed_and_preserves_answers() {
    let host = DecisionHost::default();
    let pending = invoke(&host, "s1", "ask_user", ask_args());
    let request_id = pending.pending.expect("pending question").request_id;
    *host.fail_delivery.lock().unwrap() = true;
    let answer = |step: &str, selected: Vec<&str>, text: Option<&str>| {
        nacho_contracts::decision::DecisionStepAnswer {
            step_id: step.to_owned(),
            selected: selected.into_iter().map(str::to_owned).collect(),
            text: text.map(str::to_owned),
        }
    };
    let resolved = run(api::dispatch(
        &host,
        services::DECISIONS,
        "resolve",
        json!(ResolveDecisionReq {
            request_id: request_id.clone(),
            action_id: None,
            answers: vec![
                answer("scope", vec!["linux"], None),
                answer("targets", vec!["deb"], None),
                answer("notes", vec![], Some("Short")),
            ],
        }),
    ))
    .unwrap();
    assert_eq!(resolved["status"], "failed");
    assert_eq!(resolved["result"]["ok"], false);
    assert!(
        resolved["result"]["summary"]
            .as_str()
            .unwrap()
            .contains("deliver")
    );
    let answers = resolved["result"]["answers"].as_array().unwrap();
    assert_eq!(answers.len(), 3);
    assert_eq!(answers[0]["selected"][0], "linux");
    let output = resolved["result"]["output"].as_str().unwrap();
    assert!(output.contains("Short"));
    assert!(output.contains("Delivery failed"));
    assert_eq!(render(&host, "composer_top"), Value::Null);
    assert_eq!(render(&host, "sidebar_top"), Value::Null);
}

#[test]
fn cancelling_session_cancels_open_decisions_and_rejects_stale_answers() {
    let host = DecisionHost::default();
    let pending = invoke(&host, "s1", "ask_user", ask_args());
    let request_id = pending.pending.expect("pending question").request_id;
    run(crate::api::on_event(
        &host,
        nacho_contracts::topics::AGENT_CANCEL_REQUESTED,
        json!({"session_id": "s1"}),
    ))
    .unwrap();
    let listed = list_decisions(&host, Some("s1"), true);
    let record = &listed["decisions"][0];
    assert_eq!(record["status"], "cancelled");
    assert_eq!(record["result"]["ok"], false);
    assert_eq!(record["result"]["summary"], "Cancelled");
    let stale = select(&host, &request_id, "scope", "mac");
    assert_eq!(stale["ok"], false);
    assert_eq!(render(&host, "composer_top"), Value::Null);
    assert!(host.loop_resolutions.lock().unwrap().is_empty());
}

#[test]
fn ask_user_dedups_pending_call_id_but_not_new_boot_call_id() {
    let host = DecisionHost::default();
    let first = invoke_with_call_id(&host, "s1", "ask_user", ask_args(), "mcp-aaaa-1");
    let second = invoke_with_call_id(&host, "s1", "ask_user", ask_args(), "mcp-aaaa-1");
    assert_eq!(
        first.pending.as_ref().unwrap().request_id,
        second.pending.as_ref().unwrap().request_id
    );
    let third = invoke_with_call_id(&host, "s1", "ask_user", ask_args(), "mcp-bbbb-1");
    assert_ne!(
        first.pending.as_ref().unwrap().request_id,
        third.pending.as_ref().unwrap().request_id
    );
    assert_eq!(
        list_decisions(&host, Some("s1"), false)["decisions"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

fn insert_projection(host: &DecisionHost, decision_id: &str, root: &str) {
    let record = json!({
        "id": decision_id,
        "request": {
            "session_id": root,
            "root_session_id": root,
            "title": "Cloud release",
            "summary": "Pick a target",
            "kind": {
                "kind": "questionnaire",
                "steps": [{
                    "id": "scope",
                    "title": "Which platform?",
                    "input": {
                        "type": "single_choice",
                        "options": [
                            {"id": "linux", "label": "Linux"},
                            {"id": "mac", "label": "macOS"}
                        ]
                    }
                }]
            },
            "handler": {"service": "service.github", "method": "resolve_decision"},
            "plugin_id": "nacho.decisions"
        },
        "status": "pending",
        "step": 0,
        "answers": [],
        "created_at_ms": 10
    });
    host.kv.lock().unwrap().insert(
        (
            "decision_projections".to_owned(),
            format!("deploy/{root}/{decision_id}"),
        ),
        json!({
            "deployment": "deploy",
            "root_session_id": root,
            "runtime_id": "cloudflare",
            "decision": record,
            "fetched_at_ms": 20
        }),
    );
}

fn assert_projection_redacted_and_rendered(host: &DecisionHost) {
    let listed = list_decisions(host, Some("s1"), false);
    assert_eq!(listed["decisions"][0]["id"], "cloud-dec-1");
    assert_eq!(listed["decisions"][0]["request"]["handler"], json!({}));
    let rendered = render(host, "composer_top");
    let text = rendered.to_string();
    assert!(text.contains("Cloud release"), "{text}");
}

fn assert_no_local_decision_store(host: &DecisionHost) {
    assert!(
        !host
            .kv
            .lock()
            .unwrap()
            .keys()
            .any(|(ns, _)| ns == "decisions")
    );
}

fn assert_forwarded_action(host: &DecisionHost, action_id: &str, index: usize) {
    let forwarded = host.decision_actions.lock().unwrap().clone();
    assert_eq!(forwarded.len(), index + 1);
    assert_eq!(forwarded[index]["runtime_id"], "cloudflare");
    assert_eq!(forwarded[index]["root_session_id"], "s1");
    assert_eq!(forwarded[index]["decision_id"], "cloud-dec-1");
    assert_eq!(forwarded[index]["action_id"], action_id);
}

#[test]
fn projected_decisions_merge_render_and_forward_actions_without_local_fallback() {
    let host = DecisionHost::default();
    insert_projection(&host, "cloud-dec-1", "s1");
    assert_projection_redacted_and_rendered(&host);
    let selected = ui_action(
        &host,
        "select_option",
        json!({"request_id": "cloud-dec-1", "step_id": "scope", "option_id": "linux"}),
    );
    assert_eq!(selected["ok"], true, "{selected}");
    assert_forwarded_action(&host, "select_option", 0);
    assert_eq!(
        host.decision_actions.lock().unwrap()[0]["payload"]["option_id"],
        "linux"
    );
    assert_no_local_decision_store(&host);
    let text = ui_action(
        &host,
        "submit_text:cloud-dec-1",
        json!({"field_id": "decision-cloud-dec-1-scope", "text": "linux"}),
    );
    assert_eq!(text["ok"], true, "{text}");
    assert_forwarded_action(&host, "submit_text:cloud-dec-1", 1);
    let resolve = ui_action(
        &host,
        "resolve",
        json!({"request_id": "cloud-dec-1", "action_id": "accept"}),
    );
    assert_eq!(resolve["ok"], true, "{resolve}");
    assert_forwarded_action(&host, "resolve", 2);
    *host.fail_decision_action.lock().unwrap() = true;
    let offline = ui_action(
        &host,
        "resolve",
        json!({"request_id": "cloud-dec-1", "action_id": "accept"}),
    );
    assert_eq!(offline["ok"], false, "{offline}");
    assert!(
        offline["message"]
            .as_str()
            .is_some_and(|message| message.contains("offline"))
    );
    assert_no_local_decision_store(&host);
}
#[test]
fn projected_decisions_reject_mismatched_request_ids() {
    let host = DecisionHost::default();
    insert_projection(&host, "cloud-dec-2", "s1");
    let bad = ui_action(
        &host,
        "select_option",
        json!({"request_id": "other", "step_id": "scope", "option_id": "linux"}),
    );
    assert_eq!(bad["ok"], false);
    assert!(host.decision_actions.lock().unwrap().is_empty());
    let direct = run(api::dispatch(
        &host,
        services::DECISIONS,
        "resolve",
        json!({"request_id": "cloud-dec-2", "action_id": "accept"}),
    ))
    .unwrap();
    assert_eq!(direct["ok"], true);
    assert_eq!(host.decision_actions.lock().unwrap().len(), 1);
}

#[test]
fn projected_split_approval_routes_both_segments_to_the_same_cloud_decision() {
    let host = DecisionHost::default();
    insert_projection(&host, "cloud-dec-1", "s1");
    let key = (
        "decision_projections".into(),
        "deploy/s1/cloud-dec-1".into(),
    );
    host.kv.lock().unwrap().get_mut(&key).unwrap()["decision"]["request"]["kind"] = json!({
        "kind":"approval",
        "actions":[
            {"id":"reject","label":"Reject","accepted":false,"style":"ghost"},
            {"id":"accept","label":"Accept once","style":"secondary"},
            {"id":"always_accept_thread","label":"Always accept","description":"This thread only","style":"primary"},
            {"id":"always_accept","label":"All threads","description":"Change default","menu_for":"always_accept_thread"}
        ]
    });
    let card = render(&host, "composer_top");
    let serialized = card.to_string();
    assert!(serialized.contains("split_primary"), "{serialized}");
    assert!(serialized.contains("split_menu"));
    assert!(serialized.contains("This thread only"));
    assert!(serialized.contains("Change default"));
    for (i, id) in ["always_accept_thread", "always_accept"]
        .into_iter()
        .enumerate()
    {
        let payload = json!({"request_id":"cloud-dec-1","action_id":id});
        let result = ui_action(&host, "resolve", payload.clone());
        assert_eq!(result["ok"], true);
        assert_forwarded_action(&host, "resolve", i);
        assert_eq!(host.decision_actions.lock().unwrap()[i]["payload"], payload);
    }
    let direct = ui_action(
        &host,
        "always_accept_thread",
        json!({"request_id":"cloud-dec-1"}),
    );
    assert_eq!(direct["ok"], true);
    assert_forwarded_action(&host, "always_accept_thread", 2);
    assert_no_local_decision_store(&host);
}

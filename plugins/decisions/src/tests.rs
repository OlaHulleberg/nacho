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
}

impl Default for DecisionHost {
    fn default() -> Self {
        Self {
            kv: Mutex::new(BTreeMap::new()),
            selected: Mutex::new(Some("s1".to_owned())),
            loop_resolutions: Mutex::new(Vec::new()),
            sent_threads: Mutex::new(Vec::new()),
            handler_calls: Mutex::new(Vec::new()),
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
                self.loop_resolutions.lock().unwrap().push(input);
                Ok(json!({}))
            }
            services::ORCHESTRATION if method == "send_to_thread" => {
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
    let request = InvokeToolReq {
        session_id: session.to_owned(),
        tool_name: tool_name.to_owned(),
        arguments,
        invocation: Some(ToolInvocation {
            turn_id: Some(7),
            call_id: Some("call-ask".to_owned()),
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

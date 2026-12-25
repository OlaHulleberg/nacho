#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::sync::Mutex;

use nacho_contracts::decision::{
    DecisionHandlerReq, DecisionHandlerRes, DecisionStatus, ListDecisionsReq,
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
    replies: Mutex<Vec<Value>>,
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
            replies: Mutex::new(Vec::new()),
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

    fn runtime_action(&self, input: Value) -> Result<Value, HostError> {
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

    fn handle_call(&self, service: &str, method: &str, input: Value) -> Result<Value, HostError> {
        match service {
            services::LOOP if method == "followups_apply" => {
                self.replies.lock().unwrap().push(input);
                Ok(json!({}))
            }
            services::ACP_REMOTE if method == "steer_external_turn" => {
                self.replies.lock().unwrap().push(input);
                Ok(json!({"accepted": true}))
            }
            services::STORAGE => self.handle_storage(method, input),
            "service.ui.shell" if method == "get_state" => Ok(json!({
                "selected_session_id": self.selected.lock().unwrap().clone()
            })),
            services::TOOLS | "service.ui.shell" => Ok(Value::Null),
            services::RUNTIMES if method == "decision_action" => self.runtime_action(input),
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

mod questions;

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
fn dismissing_one_question_resumes_only_its_bound_tool_once() {
    for (action, status) in [("cancel", "cancelled"), ("decline", "rejected")] {
        let host = DecisionHost::default();
        let pending = invoke(&host, "s1", "ask_user", ask_args());
        let id = pending.pending.unwrap().request_id;
        invoke_with_call_id(&host, "s1", "ask_user", ask_args(), "other");
        let resolve = || {
            run(api::dispatch(
                &host,
                services::DECISIONS,
                "resolve",
                json!({"request_id":id,"action_id":action}),
            ))
        };
        assert_eq!(resolve().unwrap()["status"], status);
        assert!(resolve().is_err());
        let list = list_decisions(&host, Some("s1"), false);
        assert_eq!(list["decisions"].as_array().unwrap().len(), 1);
        assert_eq!(list["decisions"][0]["request"]["tool"]["call_id"], "other");
        let calls = host.loop_resolutions.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0]["call_id"], "call-ask");
        assert_eq!(calls[0]["result"]["ok"], false);
        assert!(host.sent_threads.lock().unwrap().is_empty());
    }
}

#[test]
fn external_approvals_resolve_only_the_bound_request_without_running_a_followup() {
    let host = DecisionHost::default();
    let call = |session: &str, request: &str, action: &str| {
        run(api::dispatch(
            &host,
            services::DECISIONS,
            "external",
            json!({"session_id":session,"params":{"action":action,"request_id":request,"dialog":{
            "title":"Tool approval","summary":"Edit notes","kind":{"kind":"approval","actions":[
                {"id":"always","style":"primary","label":"Allow Always"},
                {"id":"once","style":"secondary","label":"Allow Once"},
                {"id":"deny","accepted":false,"label":"Decline"}]}}}}),
        ))
    };
    assert_eq!(call("s1", "wire1", "create").unwrap()["status"], "pending");
    assert!(call("s2", "wire1", "status").is_err());
    assert_eq!(call("s1", "wire1", "create").unwrap()["status"], "pending");
    run(api::dispatch(
        &host,
        services::DECISIONS,
        "resolve",
        json!({"request_id":"external-wire1","action_id":"always"}),
    ))
    .unwrap();
    assert_eq!(
        call("s1", "wire1", "status").unwrap()["action_id"],
        "always"
    );
    call("s1", "wire2", "create").unwrap();
    assert_eq!(
        call("s1", "wire2", "cancel").unwrap()["status"],
        "cancelled"
    );
    assert!(host.sent_threads.lock().unwrap().is_empty());
    assert!(host.handler_calls.lock().unwrap().is_empty());
}

#[test]
fn external_questions_allow_explicit_dismissal_without_answering_other_requests() {
    let host = DecisionHost::default();
    let call = |request: &str, action: &str| {
        run(api::dispatch(
            &host,
            services::DECISIONS,
            "external",
            json!({"session_id":"s1","params":{"action":action,"request_id":request,"dialog":{
            "title":"Question","kind":{"kind":"questionnaire","steps":[
                {"id":"q","title":"Choose","input":{"type":"text"}}]}}}}),
        ))
        .unwrap()
    };
    assert_eq!(call("other", "create")["status"], "pending");
    for (action, status) in [("cancel", "cancelled"), ("decline", "rejected")] {
        assert_eq!(call(action, "create")["status"], "pending");
        let resolve = |choice: &str| {
            run(api::dispatch(
                &host,
                services::DECISIONS,
                "resolve",
                json!({"request_id":format!("external-{action}"),"action_id":choice}),
            ))
        };
        assert!(resolve("answer").is_err());
        assert_eq!(resolve(action).unwrap()["status"], status);
        assert!(resolve(action).is_err());
        assert_eq!(call(action, "status")["status"], status);
        assert_eq!(call("other", "status")["status"], "pending");
    }
    assert!(host.loop_resolutions.lock().unwrap().is_empty());
    assert!(host.sent_threads.lock().unwrap().is_empty());
    assert!(host.handler_calls.lock().unwrap().is_empty());
}

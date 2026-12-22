#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::sync::Mutex;

use nacho_contracts::decision::DecisionHandlerReq;
use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::projects::{
    GitIsAncestorReq, GitPushExactReq, GitPushExactRes, GitRefShaReq, ProjectInfo,
    SessionProjectRes,
};
use nacho_contracts::services;
use nacho_contracts::storage::{
    KvComparePutReq, KvDeleteReq, KvGetReq, KvGetRes, KvListReq, KvListRes, KvPutReq,
};
use nacho_contracts::tools::{InvokeToolReq, InvokeToolRes};
use nacho_contracts::ui::UiActionReq;
use serde_json::{Value, json};

use crate::api;
use crate::host::{Host, HostError, HostFuture};

const MAIN_SHA: &str = "1111111111111111111111111111111111111111";
const HEAD_SHA: &str = "2222222222222222222222222222222222222222";
const OTHER_SHA: &str = "3333333333333333333333333333333333333333";

#[derive(Debug, Clone)]
struct HttpCall {
    method: String,
    url: String,
}

struct ApprovalHost {
    runtime: crate::test_runtime::Runtime,
    kv: Mutex<BTreeMap<(String, String), Value>>,
    http: Mutex<Vec<HttpCall>>,
    permissions: Mutex<Value>,
    file_sha: Mutex<Option<String>>,
    pr_head: Mutex<String>,
    ancestor: Mutex<bool>,
    remote_refs: Mutex<BTreeMap<String, String>>,
    write_failure: Mutex<Option<(u16, Value)>>,
    project: Mutex<Option<ProjectInfo>>,
    bound_sessions: Mutex<Vec<String>>,
    selected: Mutex<Option<String>>,
    push_calls: Mutex<Vec<GitPushExactReq>>,
    loop_resolutions: Mutex<Vec<Value>>,
    sent_threads: Mutex<Vec<String>>,
    decisions: Mutex<Vec<Value>>,
    listeners: Mutex<Vec<Value>>,
}

impl Default for ApprovalHost {
    fn default() -> Self {
        Self {
            runtime: Default::default(),
            kv: Mutex::new(BTreeMap::new()),
            http: Mutex::new(Vec::new()),
            permissions: Mutex::new(json!({"push": true, "triage": true})),
            file_sha: Mutex::new(None),
            pr_head: Mutex::new(HEAD_SHA.to_owned()),
            ancestor: Mutex::new(true),
            remote_refs: Mutex::new(BTreeMap::new()),
            write_failure: Mutex::new(None),
            project: Mutex::new(None),
            bound_sessions: Mutex::new(vec!["s1".to_owned()]),
            selected: Mutex::new(Some("s1".to_owned())),
            push_calls: Mutex::new(Vec::new()),
            loop_resolutions: Mutex::new(Vec::new()),
            sent_threads: Mutex::new(Vec::new()),
            decisions: Mutex::new(Vec::new()),
            listeners: Mutex::default(),
        }
    }
}

impl ApprovalHost {
    fn configured() -> Self {
        Self::default()
    }

    fn configured_ask() -> Self {
        let host = Self::configured();
        let res = host.ui_action("set_write_policy", json!({"policy": "ask"}));
        assert_eq!(res["ok"], true, "{res}");
        host
    }

    fn calls(&self) -> Vec<HttpCall> {
        self.http.lock().unwrap().clone()
    }

    fn mutations(&self) -> Vec<HttpCall> {
        self.calls()
            .into_iter()
            .filter(|call| call.method != "GET")
            .collect()
    }

    fn invoke(&self, session: &str, tool: &str, arguments: Value) -> InvokeToolRes {
        let req = InvokeToolReq {
            session_id: session.to_owned(),
            tool_name: tool.to_owned(),
            arguments,
            invocation: Some(nacho_contracts::tools::ToolInvocation {
                turn_id: None,
                call_id: Some(format!("call-{tool}")),
                external: true,
            }),
        };
        let value = run(api::dispatch(
            self,
            services::GITHUB,
            "invoke_tool",
            json!(req),
        ))
        .unwrap();
        serde_json::from_value(value).unwrap()
    }

    fn invoke_err(&self, session: &str, tool: &str, arguments: Value) -> HostError {
        let req = InvokeToolReq {
            session_id: session.to_owned(),
            tool_name: tool.to_owned(),
            arguments,
            invocation: Some(nacho_contracts::tools::ToolInvocation {
                turn_id: None,
                call_id: Some(format!("call-{tool}")),
                external: true,
            }),
        };
        run(api::dispatch(
            self,
            services::GITHUB,
            "invoke_tool",
            json!(req),
        ))
        .unwrap_err()
    }

    fn replace_token(&self, token: &str) {
        let mut payload = self.versions();
        payload["fields"] = json!({"github-cloud-token":token});
        let result = self.ui_action("cloud_connect", payload);
        assert_eq!(result["ok"], true, "{result}");
        assert!(!result.to_string().contains(token));
    }

    fn versions(&self) -> Value {
        let view = self.runtime.0.lock().unwrap();
        json!({"expected_generation":view["credential_generation"],"expected_policy_revision":view["policy_revision"]})
    }

    fn ui_action(&self, action: &str, payload: Value) -> Value {
        run(api::dispatch(
            self,
            services::GITHUB,
            "ui_action",
            json!(UiActionReq {
                surface_id: "nacho.github.approval-card".to_owned(),
                plugin_id: "nacho.github".to_owned(),
                service: services::GITHUB.to_owned(),
                action_id: action.to_owned(),
                payload,
            }),
        ))
        .unwrap()
    }

    fn resolve(&self, request_id: &str, action_id: &str) -> Value {
        let request = DecisionHandlerReq {
            request_id: request_id.to_owned(),
            action_id: Some(action_id.to_owned()),
            answers: Vec::new(),
        };
        run(api::dispatch(
            self,
            services::GITHUB,
            "resolve_decision",
            json!(request),
        ))
        .unwrap()
    }

    fn write_state(&self) -> Value {
        run(api::dispatch(
            self,
            services::GITHUB,
            "write_state",
            Value::Null,
        ))
        .unwrap()
    }

    fn render(&self, slot: &str) -> Value {
        run(api::dispatch(
            self,
            services::GITHUB,
            "render_ui",
            json!({ "slot": slot }),
        ))
        .unwrap()
    }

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
                    .map(|((_, key), value)| nacho_contracts::storage::KvEntry {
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

    fn handle_http(&self, input: Value) -> Result<Value, HostError> {
        let req: HttpRequest = serde_json::from_value(input).unwrap();
        let parsed = req
            .body
            .as_deref()
            .map(|raw| serde_json::from_str::<Value>(raw).unwrap());
        self.http.lock().unwrap().push(HttpCall {
            method: req.method.clone(),
            url: req.url.clone(),
        });
        let (status, body) = self.http_response(&req, parsed);
        Ok(serde_json::to_value(HttpResponse {
            status,
            headers: BTreeMap::new(),
            body: body.to_string(),
        })
        .unwrap())
    }

    fn http_response(&self, req: &HttpRequest, body: Option<Value>) -> (u16, Value) {
        let path = req.url.split('?').next().unwrap_or_default();
        if req.method == "GET"
            && let Some(found) = self.http_read(path)
        {
            return found;
        }
        self.http_write(req.method.as_str(), path, body)
    }

    fn http_read(&self, path: &str) -> Option<(u16, Value)> {
        if path.ends_with("/user") {
            return Some((200, json!({"login": "octocat"})));
        }
        if path.ends_with("/repos/octocat/demo") {
            let perms = self.permissions.lock().unwrap().clone();
            return Some((200, json!({"permissions": perms})));
        }
        if path.contains("/git/ref/heads/") {
            let branch = path.split("/git/ref/heads/").nth(1).unwrap_or_default();
            return Some(self.remote_ref(branch));
        }
        if path.contains("/contents/") {
            return Some(match self.file_sha.lock().unwrap().clone() {
                Some(sha) => (200, json!({"path": "README.md", "sha": sha})),
                None => (404, json!({"message": "Not Found"})),
            });
        }
        if path.ends_with("/pulls/7") {
            return Some((
                200,
                json!({
                    "number": 7,
                    "title": "Feature",
                    "state": "open",
                    "draft": false,
                    "html_url": "https://github.com/octocat/demo/pull/7",
                    "head": {"ref": "feat/x", "sha": self.pr_head.lock().unwrap().clone()},
                    "base": {"ref": "main"}
                }),
            ));
        }
        None
    }

    fn http_write(&self, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
        if let Some(failure) = self.write_failure.lock().unwrap().clone() {
            return failure;
        }
        match (method, path) {
            ("POST", p) if p.ends_with("/user/repos") => (
                201,
                json!({
                    "full_name": "octocat/demo",
                    "html_url": "https://github.com/octocat/demo",
                    "clone_url": "https://github.com/octocat/demo.git",
                    "private": true,
                    "default_branch": "main"
                }),
            ),
            ("POST", p) if p.ends_with("/git/refs") => {
                let sha = body
                    .and_then(|value| value["sha"].as_str().map(str::to_owned))
                    .unwrap_or_default();
                (
                    201,
                    json!({"ref": "refs/heads/feat/x", "object": {"sha": sha}}),
                )
            }
            ("PUT", p) if p.contains("/contents/") => (
                200,
                json!({"content": {"path": "README.md", "sha": "newsha"}, "commit": {"sha": "commit"}}),
            ),
            ("POST", p) if p.ends_with("/pulls") => (
                201,
                json!({"number": 7, "title": "Add feature", "state": "open", "draft": false, "html_url": "https://github.com/octocat/demo/pull/7", "head": {"ref": "feat/x", "sha": HEAD_SHA}, "base": {"ref": "main"}}),
            ),
            ("PUT", p) if p.ends_with("/pulls/7/merge") => {
                let expected = self.pr_head.lock().unwrap().clone();
                let submitted = body
                    .as_ref()
                    .and_then(|value| value.get("sha"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if submitted == expected {
                    (
                        200,
                        json!({"merged": true, "sha": OTHER_SHA, "message": "Merged"}),
                    )
                } else {
                    (200, json!({"merged": false, "message": "Head changed"}))
                }
            }
            ("POST", p) if p.ends_with("/issues") => (
                201,
                json!({"number": 5, "title": "Issue", "state": "open", "html_url": "https://github.com/octocat/demo/issues/5"}),
            ),
            ("POST", p) if p.contains("/comments") => (
                201,
                json!({"id": 9, "html_url": "https://github.com/octocat/demo/issues/5#issuecomment-9"}),
            ),
            _ => (200, json!({})),
        }
    }

    fn remote_ref(&self, branch: &str) -> (u16, Value) {
        if let Some(sha) = self.remote_refs.lock().unwrap().get(branch) {
            return (200, json!({"object": {"sha": sha}}));
        }
        if branch == "main" {
            return (200, json!({"object": {"sha": MAIN_SHA}}));
        }
        (404, json!({"message": "Not Found"}))
    }

    fn handle_call(&self, service: &str, method: &str, input: Value) -> Result<Value, HostError> {
        match service {
            services::STORAGE => self.handle_storage(method, input),
            services::RUNTIMES if method == "list" => Ok(crate::test_runtime::runtimes()),
            "test.runtime" if method == "integration_settings" => self
                .runtime
                .call(input, |request| self.handle_http(request)),
            services::AUTOMATIONS if method == "apply_listener" => {
                self.listeners.lock().unwrap().push(input);
                Ok(json!({"hook_id":42}))
            }
            services::ACCOUNTS => Ok(Value::Null),
            "service.ui.shell" if method == "get_state" => {
                Ok(json!({"selected_session_id": self.selected.lock().unwrap().clone()}))
            }
            services::SESSION if method == "get_session" => Ok(test_session(input)),
            services::PROJECTS
                if method == "get_session_project" || method == "get_bound_session_project" =>
            {
                let session_id = input["session_id"].as_str().unwrap_or_default().to_owned();
                let bound = method == "get_session_project"
                    || self
                        .bound_sessions
                        .lock()
                        .unwrap()
                        .iter()
                        .any(|id| id == &session_id);
                let project = if bound {
                    self.project.lock().unwrap().clone()
                } else {
                    None
                };
                Ok(serde_json::to_value(SessionProjectRes {
                    session_id,
                    project,
                })
                .unwrap())
            }
            services::GIT_LOCAL => self.handle_git(method, input),
            services::ORCHESTRATION if method == "send_to_thread" => {
                self.sent_threads
                    .lock()
                    .unwrap()
                    .push(input["message"].as_str().unwrap_or_default().to_owned());
                Ok(json!({"thread_id": input["thread_id"], "dispatched": true}))
            }
            services::LOOP if method == "resolve_tool_approval" => {
                self.loop_resolutions.lock().unwrap().push(input);
                Ok(json!({}))
            }
            services::DECISIONS if method == "create" => self.record_decision(input),
            _ => Err(HostError::new("service_not_found", service)),
        }
    }

    fn record_decision(&self, input: Value) -> Result<Value, HostError> {
        let id = input["id"].as_str().unwrap_or("dec").to_owned();
        let request = input["request"].clone();
        self.decisions.lock().unwrap().push(request.clone());
        Ok(json!({
            "id": id,
            "request": request,
            "status": "pending",
            "step": 0,
            "answers": [],
            "created_at_ms": 1
        }))
    }

    fn handle_git(&self, method: &str, input: Value) -> Result<Value, HostError> {
        match method {
            "ref_sha" => {
                let req: GitRefShaReq = serde_json::from_value(input).unwrap();
                let sha = if req.reference.starts_with(HEAD_SHA)
                    || req.reference == "refs/heads/feature"
                    || req.reference == "refs/heads/feat/x"
                {
                    Some(HEAD_SHA.to_owned())
                } else if req.reference == "refs/heads/main" {
                    Some(MAIN_SHA.to_owned())
                } else {
                    None
                };
                Ok(serde_json::to_value(sha).unwrap())
            }
            "is_ancestor" => {
                let _req: GitIsAncestorReq = serde_json::from_value(input).unwrap();
                Ok(Value::Bool(*self.ancestor.lock().unwrap()))
            }
            "origin_url" => Ok(Value::String("https://github.com/octocat/demo".to_owned())),
            "push_exact" => {
                let req: GitPushExactReq = serde_json::from_value(input).unwrap();
                let branch = req
                    .refspec
                    .split_once(':')
                    .map(|(_, dest)| dest.trim_start_matches("refs/heads/"))
                    .unwrap_or_default()
                    .to_owned();
                self.remote_refs
                    .lock()
                    .unwrap()
                    .insert(branch, req.source_oid.clone());
                let res = GitPushExactRes {
                    remote_url: req.remote_url.clone(),
                    stdout: "pushed".to_owned(),
                    stderr: String::new(),
                    exit_code: 0,
                };
                self.push_calls.lock().unwrap().push(req);
                Ok(serde_json::to_value(res).unwrap())
            }
            _ => Err(HostError::new("unknown_method", method)),
        }
    }
}

impl Host for ApprovalHost {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        let out = self.handle_call(service, method, input);
        Box::pin(async move { out })
    }

    fn emit<'a>(&'a self, _topic: &'a str, _data: Value) -> HostFuture<'a, Result<(), HostError>> {
        Box::pin(async { Ok(()) })
    }
}

fn test_session(input: Value) -> Value {
    match input["id"].as_str() {
        Some("child" | "fork") => json!({"session":{
            "id":input["id"],"title":"Child","parent_session_id":"s1",
            "kind":if input["id"]=="child" {"subagent"} else {"fork"}
        }}),
        _ => json!({"session": null}),
    }
}

fn run<F: std::future::Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(future)
}

fn pending_request_id(res: &InvokeToolRes) -> String {
    res.pending
        .as_ref()
        .expect("expected pending approval")
        .request_id
        .clone()
}

fn demo_project() -> ProjectInfo {
    ProjectInfo {
        id: "p1".to_owned(),
        name: "demo".to_owned(),
        root_path: "/tmp/nacho-demo".to_owned(),
        remote_url: Some("https://github.com/octocat/demo".to_owned()),
        git_branch: Some("feature".to_owned()),
        changed_count: 0,
    }
}

fn put_file_args() -> Value {
    json!({
        "owner": "octocat",
        "repo": "demo",
        "path": "README.md",
        "content": "hello",
        "message": "Update README",
        "branch": "feature"
    })
}

#[test]
fn reads_are_prompt_free_and_approval_is_required_before_mutation() {
    let host = ApprovalHost::configured_ask();
    *host.file_sha.lock().unwrap() = Some("oldsha".to_owned());
    let read = host.invoke(
        "s1",
        "github_get_file",
        json!({"owner": "octocat", "repo": "demo", "path": "README.md"}),
    );
    assert!(read.ok);
    assert!(read.pending.is_none());

    let pending = host.invoke("s1", "github_put_file", put_file_args());
    assert!(!pending.ok);
    let request_id = pending_request_id(&pending);
    assert!(host.mutations().is_empty());

    let rejected = host.resolve(&request_id, "reject");
    assert_eq!(rejected["status"], "rejected");
    assert!(host.mutations().is_empty());
    assert_eq!(host.write_state()["pending"], json!([]));

    let second = host.invoke("s1", "github_put_file", put_file_args());
    let second_id = pending_request_id(&second);
    assert_ne!(second_id, request_id);
    let accepted = host.resolve(&second_id, "accept");
    assert_eq!(accepted["ok"], true, "{accepted}");
    assert_eq!(host.mutations().len(), 1);
    assert_eq!(host.mutations()[0].method, "PUT");

    let third = host.invoke("s1", "github_put_file", put_file_args());
    assert!(third.pending.is_some());
}

#[test]
fn always_accept_applies_to_future_threads_until_reset() {
    let host = ApprovalHost::configured_ask();
    let first = host.invoke(
        "s1",
        "github_create_branch",
        json!({"owner": "octocat", "repo": "demo", "branch": "feat/x", "from_branch": "main"}),
    );
    let request_id = pending_request_id(&first);
    let always = host.resolve(&request_id, "always_accept");
    assert_eq!(always["ok"], true);
    assert_eq!(host.write_state()["write_policy"], "full_access");

    let other_thread = host.invoke(
        "s2",
        "github_create_branch",
        json!({"owner": "octocat", "repo": "demo", "branch": "feat/y", "from_branch": "main"}),
    );
    assert!(other_thread.ok);
    assert!(other_thread.pending.is_none());

    let reset = host.ui_action("reset_write_grants", Value::Null);
    assert_eq!(reset["ok"], true);
    assert_eq!(host.write_state()["write_policy"], "ask");
    let prompted = host.invoke(
        "s2",
        "github_create_branch",
        json!({"owner": "octocat", "repo": "demo", "branch": "feat/z", "from_branch": "main"}),
    );
    assert!(prompted.pending.is_some());
}

#[test]
fn read_only_credential_blocks_accept_and_account_switch_invalidates_request() {
    let host = ApprovalHost::configured_ask();
    *host.permissions.lock().unwrap() = json!({"push": false, "triage": false});
    let pending = host.invoke("s1", "github_put_file", put_file_args());
    let request_id = pending_request_id(&pending);
    let state = host.write_state();
    assert!(
        state["pending"][0]["warning"]
            .as_str()
            .unwrap()
            .contains("Connect a write-capable account")
    );
    let blocked = host.resolve(&request_id, "accept");
    assert_eq!(blocked["ok"], false);
    assert!(host.mutations().is_empty());

    *host.permissions.lock().unwrap() = json!({"push": true, "triage": true});
    let pending = host.invoke("s1", "github_put_file", put_file_args());
    let request_id = pending_request_id(&pending);
    host.replace_token("ghp_new_account");
    let switched = host.resolve(&request_id, "accept");
    assert_eq!(switched["ok"], false);
    assert!(host.mutations().is_empty());
}

#[test]
fn changed_file_and_merge_head_are_rejected_after_approval() {
    let host = ApprovalHost::configured_ask();
    *host.file_sha.lock().unwrap() = Some("olds".to_owned());
    let pending = host.invoke("s1", "github_put_file", put_file_args());
    let request_id = pending_request_id(&pending);
    *host.file_sha.lock().unwrap() = Some("moved".to_owned());
    let accepted = host.resolve(&request_id, "accept");
    assert_eq!(accepted["ok"], false);
    assert!(host.mutations().is_empty());

    let merge = host.invoke(
        "s1",
        "github_merge_pr",
        json!({"owner": "octocat", "repo": "demo", "number": 7}),
    );
    let merge_id = pending_request_id(&merge);
    *host.pr_head.lock().unwrap() = OTHER_SHA.to_owned();
    let attempted = host.resolve(&merge_id, "accept");
    assert_eq!(attempted["ok"], false);
}

#[test]
fn concurrent_decisions_execute_at_most_once() {
    let host = ApprovalHost::configured_ask();
    let pending = host.invoke("s1", "github_put_file", put_file_args());
    let request_id = pending_request_id(&pending);
    let first = host.resolve(&request_id, "accept");
    let second = host.resolve(&request_id, "reject");
    assert_eq!(first["ok"], true, "{first}");
    assert_eq!(second["ok"], false);
    assert_eq!(host.mutations().len(), 1);
}

#[test]
fn direct_service_writes_fail_without_grant() {
    let host = ApprovalHost::configured_ask();
    let blocked = run(api::dispatch(
        &host,
        services::GITHUB,
        "create_issue",
        json!({"owner": "octocat", "repo": "demo", "title": "Issue"}),
    ));
    assert_eq!(blocked.unwrap_err().code, "approval_required");

    let pending = host.invoke(
        "s1",
        "github_create_issue",
        json!({"owner": "octocat", "repo": "demo", "title": "Issue"}),
    );
    let request_id = pending_request_id(&pending);
    let always = host.resolve(&request_id, "always_accept");
    assert_eq!(always["ok"], true);
    let executed = run(api::dispatch(
        &host,
        services::GITHUB,
        "create_issue",
        json!({"owner": "octocat", "repo": "demo", "title": "Second"}),
    ))
    .unwrap();
    assert_eq!(executed["number"], 5);
}

fn assert_put_file_decision(decision: &Value) {
    assert_eq!(decision["title"], "GitHub write approval required");
    assert_eq!(decision["icon"], "file-pen");
    assert!(
        decision["inbox_label"]
            .as_str()
            .unwrap()
            .ends_with("README.md")
    );
    let fields = decision["review"].as_array().unwrap();
    assert!(fields.contains(&json!({"label": "Account", "value": "octocat"})));
    assert!(fields.contains(&json!({"label": "Branch", "value": "feature"})));
    assert!(fields.contains(&json!({"label": "Preview", "value": "hello"})));
    assert_eq!(decision["tool"]["session_id"], "s1");
    assert_eq!(decision["tool"]["call_id"], "call-github_put_file");
    assert!(
        decision["summary"]
            .as_str()
            .unwrap()
            .contains("README.md in octocat/demo")
    );
    assert_split_actions(decision);
}

fn assert_split_actions(decision: &Value) {
    let actions = decision["kind"]["actions"].as_array().expect("actions");
    let ids: Vec<&str> = actions.iter().filter_map(|a| a["id"].as_str()).collect();
    assert_eq!(
        ids,
        vec!["reject", "accept", "always_accept_thread", "always_accept"]
    );
    assert_eq!(actions[1]["label"], "Accept once");
    assert_eq!(actions[1]["style"], "secondary");
    assert_eq!(actions[2]["label"], "Always accept");
    assert_eq!(actions[2]["style"], "primary");
    assert_eq!(actions[3]["label"], "Auto Accept for All Threads");
    assert_eq!(actions[3]["menu_for"], actions[2]["id"]);
    assert_eq!(decision["handler"]["service"], services::GITHUB);
    assert_eq!(decision["handler"]["method"], "resolve_decision");
}

#[test]
fn settings_render_and_publish_decision_actions() {
    let host = ApprovalHost::configured_ask();
    let pending = host.invoke("s1", "github_put_file", put_file_args());
    let request_id = pending_request_id(&pending);
    let decisions = host.decisions.lock().unwrap().clone();
    let decision = decisions.last().expect("decision request");
    assert_put_file_decision(decision);
    let settings = host.render("settings:github");
    let settings_text = settings.to_string();
    assert!(settings_text.contains("Ask before writing"));
    assert!(settings_text.contains("Connected as octocat"));
    assert!(settings_text.contains("1 request needs your approval"));
    assert!(settings_text.contains("Review in For you."));
    assert!(!settings_text.contains(&request_id));
}

#[test]
fn blocked_credential_decision_offers_settings_instead_of_accept() {
    let host = ApprovalHost::configured_ask();
    *host.permissions.lock().unwrap() = json!({"push": false, "triage": false});
    let pending = host.invoke("s1", "github_put_file", put_file_args());
    let decisions = host.decisions.lock().unwrap().clone();
    let decision = decisions.last().expect("decision request");
    let actions = decision["kind"]["actions"].as_array().expect("actions");
    let ids: Vec<&str> = actions.iter().filter_map(|a| a["id"].as_str()).collect();
    assert_eq!(ids, vec!["reject", "open_settings"]);
    assert_eq!(actions[1]["ui_action"]["action_id"], "set_settings_tab");
    assert_eq!(actions[1]["ui_action"]["payload"]["tab"], "github");
    assert!(pending.pending.is_some());
}

#[test]
fn push_prepares_exact_commit_and_executes_without_second_prompt_with_grant() {
    let host = ApprovalHost::configured_ask();
    *host.project.lock().unwrap() = Some(ProjectInfo {
        id: "p1".to_owned(),
        name: "demo".to_owned(),
        root_path: "/tmp/nacho-demo".to_owned(),
        remote_url: Some("https://github.com/octocat/demo".to_owned()),
        git_branch: Some("feature".to_owned()),
        changed_count: 0,
    });
    let pending = host.invoke("s1", "github_push", json!({}));
    let request_id = pending_request_id(&pending);
    let state = host.write_state();
    let request = &state["pending"][0];
    assert_eq!(request["summary"], "Push branch feature to octocat/demo");
    assert_eq!(request["op"]["source_sha"], HEAD_SHA);
    assert!(host.push_calls.lock().unwrap().is_empty());

    let accepted = host.resolve(&request_id, "accept");
    assert_eq!(accepted["ok"], true, "{accepted}");
    let calls = host.push_calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    let call = &calls[0];
    assert_eq!(call.root, "/tmp/nacho-demo");
    assert_eq!(call.remote, "origin");
    assert_eq!(call.remote_url, "https://github.com/octocat/demo.git");
    assert_eq!(call.source_oid, HEAD_SHA);
    assert_eq!(call.refspec, format!("{HEAD_SHA}:refs/heads/feature"));
    assert_eq!(call.expected_old_oid, None);
    assert!(!serde_json::to_string(call).unwrap().contains("ghp_write"));
    assert_eq!(
        host.remote_refs
            .lock()
            .unwrap()
            .get("feature")
            .map(String::as_str),
        Some(HEAD_SHA)
    );
}

#[test]
fn push_rejects_non_fast_forward_before_prompt() {
    let host = ApprovalHost::configured_ask();
    *host.project.lock().unwrap() = Some(demo_project());
    host.remote_refs
        .lock()
        .unwrap()
        .insert("feature".to_owned(), OTHER_SHA.to_owned());
    *host.ancestor.lock().unwrap() = false;
    let err = run(api::dispatch(
        &host,
        services::GITHUB,
        "invoke_tool",
        json!(InvokeToolReq {
            session_id: "s1".to_owned(),
            tool_name: "github_push".to_owned(),
            arguments: json!({}),
            invocation: None,
        }),
    ))
    .unwrap_err();
    assert_eq!(err.code, "non_fast_forward");
    assert!(host.mutations().is_empty());
    assert!(
        !host
            .calls()
            .iter()
            .any(|call| call.url.contains("/compare"))
    );
}

#[test]
fn full_access_is_default_and_ask_policy_persists_across_credential_change() {
    let host = ApprovalHost::configured();
    assert_eq!(host.write_state()["write_policy"], "full_access");
    let auto = host.invoke(
        "s1",
        "github_create_issue",
        json!({"owner": "octocat", "repo": "demo", "title": "Default"}),
    );
    assert!(auto.ok && auto.pending.is_none(), "{auto:?}");
    assert_eq!(host.mutations().len(), 1);
    let ask = host.ui_action("set_write_policy", json!({"policy": "ask"}));
    assert_eq!(ask["ok"], true, "{ask}");
    let pending = host.invoke(
        "s1",
        "github_create_branch",
        json!({"owner": "octocat", "repo": "demo", "branch": "feat/x", "from_branch": "main"}),
    );
    assert!(pending.pending.is_some());
    host.replace_token("ghp_rotated");
    assert_eq!(host.write_state()["write_policy"], "ask");
    let prompted = host.invoke(
        "s1",
        "github_create_branch",
        json!({"owner": "octocat", "repo": "demo", "branch": "feat/y", "from_branch": "main"}),
    );
    assert!(prompted.pending.is_some());
}

#[test]
fn full_access_credential_warning_blocks_write_without_prompt() {
    let host = ApprovalHost::configured();
    *host.permissions.lock().unwrap() = json!({"push": false, "triage": false});
    let blocked = host.invoke("s1", "github_put_file", put_file_args());
    assert!(!blocked.ok);
    assert!(blocked.pending.is_none());
    assert!(
        blocked.summary.contains("Connect a write-capable account"),
        "{}",
        blocked.summary
    );
    assert!(host.mutations().is_empty());
    let state = host.write_state();
    assert!(state["credential_issue"].is_object(), "{state}");
}

#[test]
fn push_existing_branch_uses_local_ancestry_not_compare_api() {
    let host = ApprovalHost::configured_ask();
    *host.project.lock().unwrap() = Some(ProjectInfo {
        id: "p1".to_owned(),
        name: "demo".to_owned(),
        root_path: "/tmp/nacho-demo".to_owned(),
        remote_url: Some("https://github.com/octocat/demo".to_owned()),
        git_branch: Some("feature".to_owned()),
        changed_count: 0,
    });
    host.remote_refs
        .lock()
        .unwrap()
        .insert("feature".to_owned(), MAIN_SHA.to_owned());
    let pending = host.invoke("s1", "github_push", json!({}));
    assert!(pending.pending.is_some(), "{pending:?}");
    let state = host.write_state();
    let request = &state["pending"][0];
    assert_eq!(request["op"]["source_sha"], HEAD_SHA);
    assert_eq!(request["op"]["expected_remote_sha"], MAIN_SHA);
    assert!(
        !host
            .calls()
            .iter()
            .any(|call| call.url.contains("/compare"))
    );
}

#[test]
fn permission_failure_records_credential_issue_for_tool_and_direct_writes() {
    let host = ApprovalHost::configured();
    *host.write_failure.lock().unwrap() = Some((
        403,
        json!({"message": "Resource not accessible by integration"}),
    ));
    let failed = host.invoke(
        "s1",
        "github_create_issue",
        json!({"owner": "octocat", "repo": "demo", "title": "Forbidden"}),
    );
    assert!(!failed.ok);
    assert!(failed.pending.is_none());
    let state = host.write_state();
    assert!(state["credential_issue"].is_object(), "{state}");

    let direct_host = ApprovalHost::configured();
    *direct_host.write_failure.lock().unwrap() = Some((
        403,
        json!({"message": "Resource not accessible by integration"}),
    ));
    let err = run(api::dispatch(
        &direct_host,
        services::GITHUB,
        "create_issue",
        json!({"owner": "octocat", "repo": "demo", "title": "Direct forbidden"}),
    ))
    .unwrap_err();
    assert_eq!(err.code, "github_http_error");
    let state = direct_host.write_state();
    assert!(state["credential_issue"].is_object(), "{state}");
}

#[test]
fn public_issues_comments_and_cross_fork_prs_skip_push_precheck() {
    let host = ApprovalHost::configured();
    *host.permissions.lock().unwrap() = json!({"push": false, "triage": false});
    host.remote_refs
        .lock()
        .unwrap()
        .insert("feat/x".to_owned(), HEAD_SHA.to_owned());
    let issue = host.invoke(
        "s1",
        "github_create_issue",
        json!({"owner": "octocat", "repo": "demo", "title": "Public issue"}),
    );
    assert!(issue.ok, "{issue:?}");
    let comment = host.invoke(
        "s1",
        "github_comment_issue",
        json!({"owner": "octocat", "repo": "demo", "number": 5, "body": "hello"}),
    );
    assert!(comment.ok, "{comment:?}");
    let pr = host.invoke(
        "s1",
        "github_create_pr",
        json!({
            "owner": "octocat",
            "repo": "demo",
            "title": "Fork PR",
            "head": "fork:feat/x",
            "base": "main"
        }),
    );
    assert!(pr.ok, "{pr:?}");
    assert_eq!(host.mutations().len(), 3);
    let labeled = host.invoke(
        "s1",
        "github_create_issue",
        json!({
            "owner": "octocat",
            "repo": "demo",
            "title": "Labeled issue",
            "labels": ["bug"]
        }),
    );
    assert!(!labeled.ok);
    assert!(
        labeled.summary.contains("cannot write to octocat/demo"),
        "{}",
        labeled.summary
    );
    assert_eq!(host.mutations().len(), 3);
}

#[test]
fn missing_or_corrupt_account_fails_closed_despite_legacy_settings() {
    let host = ApprovalHost::configured();
    host.kv.lock().unwrap().insert(
        ("github".into(), "config".into()),
        json!({"token":"ghp_old","account":"legacy"}),
    );
    host.kv.lock().unwrap().insert(
        ("github".into(), "write_policy".into()),
        json!("full_access"),
    );
    for view in [
        json!({}),
        json!({"connected":true,"policy":"broken","credential_generation":1,"policy_revision":1}),
    ] {
        *host.runtime.0.lock().unwrap() = view;
        let error = host.invoke_err(
            "s1",
            "github_create_issue",
            json!({"owner":"octocat","repo":"demo","title":"invalid"}),
        );
        assert_eq!(error.code, "github_authority_unavailable");
        let page = host.render("settings:github").to_string();
        assert!(page.contains("GitHub settings are unavailable"));
        assert!(!page.contains("cloud_connect") && !page.contains("Default access"));
    }
    assert!(host.calls().is_empty());
}

#[test]
fn approval_facts_bound_issue_body_preview() {
    let host = ApprovalHost::configured_ask();
    let long_body = format!("{}TAIL", "a".repeat(500));
    let pending = host.invoke(
        "s1",
        "github_create_issue",
        json!({
            "owner": "octocat",
            "repo": "demo",
            "title": "Issue with body",
            "body": long_body
        }),
    );
    assert!(pending.pending.is_some());
    let first = host.decisions.lock().unwrap().last().cloned().unwrap();
    let body = first["review"]
        .as_array()
        .unwrap()
        .iter()
        .find(|field| field["label"] == "Body")
        .and_then(|field| field["value"].as_str())
        .unwrap()
        .to_owned();
    assert!(body.starts_with("aaaa"));
    assert!(body.len() <= 243);
    assert!(!body.contains("TAIL"));
}

#[test]
fn approval_facts_show_pr_comment_commit_and_push_context() {
    let host = ApprovalHost::configured_ask();
    *host.project.lock().unwrap() = Some(demo_project());
    host.remote_refs
        .lock()
        .unwrap()
        .insert("feature".to_owned(), HEAD_SHA.to_owned());
    let calls = [
        (
            "github_create_pr",
            json!({
                "owner": "octocat",
                "repo": "demo",
                "title": "PR with body",
                "head": "feature",
                "base": "main",
                "body": "PR summary"
            }),
        ),
        (
            "github_comment_issue",
            json!({"owner": "octocat", "repo": "demo", "number": 5, "body": "Comment text"}),
        ),
        (
            "github_commit_files",
            json!({
                "owner": "octocat",
                "repo": "demo",
                "branch": "feature",
                "parent_sha": MAIN_SHA,
                "message": "Update files",
                "files": [{"path": "src/a.rs", "content": "fn a() {}"}],
                "deleted_paths": ["old.rs"]
            }),
        ),
        ("github_push", json!({})),
    ];
    for (tool, args) in calls {
        let res = host.invoke("s1", tool, args);
        assert!(res.pending.is_some(), "{tool}: {res:?}");
    }
    let decisions = host.decisions.lock().unwrap().clone();
    let texts: Vec<String> = decisions
        .iter()
        .map(|decision| decision["review"].to_string())
        .collect();
    assert!(texts.iter().any(|text| text.contains("PR summary")));
    assert!(texts.iter().any(|text| text.contains("Comment text")));
    assert!(texts.iter().any(|text| text.contains("src/a.rs (9 bytes)")));
    assert!(texts.iter().any(|text| text.contains("old.rs (deleted)")));
    assert!(texts.iter().any(|text| text.contains("/tmp/nacho-demo")));
    assert!(texts.iter().any(|text| text.contains("feature")));
}

#[test]
fn push_requires_bound_project_and_accepts_ssh_and_rejects_unrelated_hosts() {
    let host = ApprovalHost::configured_ask();
    *host.project.lock().unwrap() = Some(ProjectInfo {
        id: "p1".to_owned(),
        name: "demo".to_owned(),
        root_path: "/tmp/nacho-demo".to_owned(),
        remote_url: Some("https://github.com/octocat/demo".to_owned()),
        git_branch: Some("feature".to_owned()),
        changed_count: 0,
    });
    let unbound = host.invoke_err("s2", "github_push", json!({}));
    assert_eq!(unbound.code, "push_requires_project");

    host.project.lock().unwrap().as_mut().unwrap().remote_url =
        Some("ssh://git@github.com/octocat/demo.git".to_owned());
    let pending = host.invoke("s1", "github_push", json!({}));
    assert!(pending.pending.is_some(), "{pending:?}");
    let state = host.write_state();
    assert_eq!(
        state["pending"][0]["op"]["remote_url"],
        "https://github.com/octocat/demo.git"
    );

    host.project.lock().unwrap().as_mut().unwrap().remote_url =
        Some("git@git.enterprise.test:octocat/demo.git".into());
    let rejected = host.invoke_err("s1", "github_push", json!({}));
    assert_eq!(rejected.code, "push_requires_github_remote");
}

#[test]
fn push_rejects_malformed_arguments() {
    let host = ApprovalHost::configured();
    *host.project.lock().unwrap() = Some(ProjectInfo {
        id: "p1".to_owned(),
        name: "demo".to_owned(),
        root_path: "/tmp/nacho-demo".to_owned(),
        remote_url: Some("https://github.com/octocat/demo".to_owned()),
        git_branch: Some("feature".to_owned()),
        changed_count: 0,
    });
    for args in [
        json!({"branch": 42}),
        json!({"branch": ""}),
        json!({"branch": "feature", "extra": true}),
    ] {
        let err = host.invoke_err("s1", "github_push", args);
        assert_eq!(err.code, "invalid_argument");
    }
    assert!(host.mutations().is_empty());
}

#[test]
fn push_uses_local_git_with_explicit_lease_and_no_rest_token() {
    let host = ApprovalHost::configured_ask();
    *host.project.lock().unwrap() = Some(ProjectInfo {
        id: "p1".to_owned(),
        name: "demo".to_owned(),
        root_path: "/tmp/nacho-demo".to_owned(),
        remote_url: Some("https://github.com/octocat/demo".to_owned()),
        git_branch: Some("feature".to_owned()),
        changed_count: 0,
    });
    host.remote_refs
        .lock()
        .unwrap()
        .insert("feature".to_owned(), MAIN_SHA.to_owned());
    let pending = host.invoke("s1", "github_push", json!({}));
    let request_id = pending_request_id(&pending);
    let accepted = host.resolve(&request_id, "accept");
    assert_eq!(accepted["ok"], true, "{accepted}");
    let calls = host.push_calls.lock().unwrap();
    let call = calls.last().unwrap();
    assert_eq!(call.remote, "origin");
    assert_eq!(call.remote_url, "https://github.com/octocat/demo.git");
    assert_eq!(call.source_oid, HEAD_SHA);
    assert_eq!(call.refspec, format!("{HEAD_SHA}:refs/heads/feature"));
    assert_eq!(call.expected_old_oid.as_deref(), Some(MAIN_SHA));
    let serialized = serde_json::to_string(call).unwrap();
    assert!(!serialized.contains("ghp_write"));
    assert_eq!(host.mutations().len(), 0);
}

#[test]
fn pending_write_requests_dedup_by_call_id_and_new_call_creates_new_request() {
    let host = ApprovalHost::configured_ask();
    let first = host.invoke("s1", "github_put_file", put_file_args());
    let first_id = pending_request_id(&first);
    let same = host.invoke("s1", "github_put_file", put_file_args());
    assert_eq!(pending_request_id(&same), first_id);
    let req = InvokeToolReq {
        session_id: "s1".to_owned(),
        tool_name: "github_put_file".to_owned(),
        arguments: put_file_args(),
        invocation: Some(nacho_contracts::tools::ToolInvocation {
            turn_id: None,
            call_id: Some("call-github_put_file-restarted".to_owned()),
            external: true,
        }),
    };
    let other = serde_json::from_value::<InvokeToolRes>(
        run(api::dispatch(
            &host,
            services::GITHUB,
            "invoke_tool",
            json!(req),
        ))
        .unwrap(),
    )
    .unwrap();
    assert_ne!(pending_request_id(&other), first_id);
}

#[path = "repository_tests.rs"]
mod repository_tests;

#[test]
fn managed_listener_requires_approval_with_matching_session_and_policy() {
    let host = ApprovalHost::configured_ask();
    let submit = |session: &str| {
        let request = json!({
            "session_id":session, "tool_name":"listener_create",
            "arguments":{
                "session":session, "action":"listener_create",
                "config":{"name":"Reviewer","repository":"octocat/demo",
                    "events":["pull_request.opened"],"prompt":"Review this PR"}
            }
        });
        run(api::dispatch_with_caller(
            &host,
            Some("nacho.automations"),
            services::GITHUB,
            "submit_listener",
            request,
        ))
    };
    assert_eq!(submit("child").unwrap_err().code, "invalid_listener");
    let pending = || {
        let response = serde_json::from_value(submit("s1").unwrap()).unwrap();
        pending_request_id(&response)
    };
    let id = pending();
    assert_eq!(id, pending());
    assert_eq!(host.decisions.lock().unwrap().len(), 1);
    let decision = host.decisions.lock().unwrap()[0].clone();
    assert!(
        decision["detail"]
            .as_str()
            .unwrap()
            .contains("pull_request.opened")
    );
    assert!(decision["review"].to_string().contains("Review this PR"));
    host.resolve(&id, "reject");
    assert!(host.listeners.lock().unwrap().is_empty());
    let id = pending();
    assert_eq!(host.resolve(&id, "accept")["ok"], true);
    assert_eq!(host.resolve(&id, "accept")["ok"], false);
    let applied = host.listeners.lock().unwrap().clone();
    assert_eq!(applied.len(), 1);
    assert_eq!(applied[0]["plan"]["session"], "s1");
    assert!(applied[0]["expected_generation"].is_number());
    assert!(applied[0]["expected_policy_revision"].is_number());
    assert_eq!(
        host.ui_action("set_write_policy", json!({"policy":"read_only"}))["ok"],
        true
    );
    assert_eq!(submit("s1").unwrap_err().code, "github_read_only");
}

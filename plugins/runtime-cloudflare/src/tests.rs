#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, VecDeque};
use std::future::Future;
use std::sync::Mutex;

use nacho_contracts::agent::TurnRes;
use nacho_contracts::projects::ShellRunReq;
use nacho_contracts::providers::ReadEnvKeyReq;
use nacho_contracts::runtime::{
    IntegrationSettingsRes, RegisterRuntimeReq, RuntimeReadiness, SetDefaultRuntimeReq,
};
use nacho_contracts::services;
use nacho_contracts::storage::{KvDeleteReq, KvGetReq, KvPutReq};
use nacho_contracts::topics;
use nacho_contracts::ui::UiActionRes;
use serde_json::{Value, json};

use crate::api::{self, CloudflareConfig};
use crate::host::{Host, HostError, HostFuture};
use crate::manifest::{ID, RUNTIME_ID, SERVICE};
use crate::native::RuntimeCloudflareNativePlugin;
use crate::provision;

#[derive(Default)]
struct FakeHost {
    active_work: Mutex<usize>,
    timers: Mutex<Vec<Value>>,
    watches: Mutex<Vec<Value>>,
    unwatches: Mutex<Vec<Value>>,
    writer: Mutex<Option<String>>,
    racing_writer: Mutex<bool>,
    trace: Mutex<Vec<(String, Value)>>,
    replayed: Mutex<Vec<String>>,
    deployment_log: Mutex<Vec<Value>>,
    store: Mutex<BTreeMap<(String, String), Value>>,
    env: Mutex<BTreeMap<String, String>>,
    calls: Mutex<Vec<String>>,
    emitted: Mutex<Vec<String>>,
    registered: Mutex<Vec<Value>>,
    shell_responses: Mutex<VecDeque<Value>>,
    shell_requests: Mutex<Vec<ShellRunReq>>,
    http: Mutex<Option<Value>>,
    http_responses: Mutex<VecDeque<Value>>,
    http_requests: Mutex<Vec<Value>>,
    appended_events: Mutex<Vec<Value>>,
    enable_parallel: Mutex<bool>,
    accounts: Mutex<Vec<Value>>,
    ui_actions: Mutex<Vec<(String, Value)>>,
    compute_ui_ok: Mutex<bool>,
}

impl FakeHost {
    fn handle(&self, service: &str, method: &str, input: Value) -> Result<Value, HostError> {
        match (service, method) {
            (services::PROJECTS, "get_session_project" | "get_bound_session_project")
                if input["session_id"] == "portable" =>
            {
                Ok(json!({"session_id":"portable","project":{"id":"bound","name":"Remote","root_path":"  "}}))
            }
            (services::PROJECTS, "get_bound_session_project")
                if input["session_id"] == "sync-fail" =>
            {
                Err(HostError::new("fs_io", "workspace unreadable"))
            }
            (services::PROJECTS, "list") => Ok(json!({
                "active_project_id":"local",
                "projects":[{"id":"local","name":"Other","root_path":"/unrelated"}]
            })),
            (services::KERNEL_CONTROL, "status") => {
                let count = *self.active_work.lock().unwrap();
                Ok(json!({"active_work_count":count, "is_idle":count == 0}))
            }
            (services::KERNEL_CONTROL, "call_parallel") if *self.enable_parallel.lock().unwrap() => {
                self.handle_parallel(input)
            }
            (services::STORAGE, _) => self.handle_storage(method, input),
            (services::SESSION, "append_event") => {
                self.appended_events
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .push(input);
                Ok(Value::Null)
            }
            (services::RUNTIMES, "register") => self.register(input),
            (services::RUNTIMES, "set_default") => self.set_default(input),
            (services::RUNTIMES, "list") => Ok(self.runtimes_list()),
            (services::ACCOUNTS, "register") => {
                self.accounts.lock().unwrap().push(input);
                Ok(Value::Null)
            }
            (services::ACCOUNTS, "unregister") => Ok(Value::Null),
            (services::TIMER, "schedule") => {
                self.timers.lock().unwrap().push(input);
                Ok(Value::Null)
            }
            (services::TIMER, "cancel_owner" | "sleep") => Ok(Value::Null),
            ("service.ui.shell", "register_slot_provider" | "unregister_plugin") => Ok(Value::Null),
            ("service.ui.shell" | "service.ui.compute", "ui_action") => {
                self.handle_ui_action(service, input)
            }
            (services::ENV, "read_env_key") => self.read_env_key(input),
            (services::SHELL_LOCAL, "run") => self.shell_run(input),
            (services::HTTP, "watch" | "unwatch" | "stream_state") => self.watch(method, input),
            (services::HTTP, "request") => self.http_request(input),
            (services::HTTP, "replay_session") => {
                self.replayed.lock().unwrap().push(input["session_id"].as_str().unwrap().into());
                Ok(Value::Null)
            }
            (services::HTTP, "request_stream") => self.http_request(input),
            _ => Err(HostError::new("unknown", "unknown call")),
        }
    }

    fn handle_ui_action(&self, service: &str, input: Value) -> Result<Value, HostError> {
        self.ui_actions
            .lock()
            .unwrap()
            .push((service.to_owned(), input));
        if service == "service.ui.compute" && !*self.compute_ui_ok.lock().unwrap() {
            return Err(HostError::new("unavailable", "ui-compute disabled"));
        }
        Ok(json!({ "ok": true, "message": null, "data": null }))
    }

    fn handle_parallel(&self, input: Value) -> Result<Value, HostError> {
        let calls: Vec<nacho_contracts::protocol::ParallelCall> =
            serde_json::from_value(input).unwrap();
        let results: Vec<Result<Value, String>> = calls
            .into_iter()
            .map(|call| {
                self.handle(&call.service, &call.method, call.input)
                    .map_err(|e| e.message)
            })
            .collect();
        Ok(json!(results))
    }

    fn handle_storage(&self, method: &str, input: Value) -> Result<Value, HostError> {
        match method {
            "log_append" => {
                let mut log = self.deployment_log.lock().unwrap();
                log.push(input);
                Ok(json!({"seq": log.len()}))
            }
            "kv_list" => self.list_entries(input),
            "log_tail" => Ok(json!({"entries":[]})),
            "kv_get" => self.kv_get(input),
            "kv_put" => self.kv_put(input),
            "kv_compare_put" => {
                if self.kv_get(input.clone())?["value"] != input["expected"] {
                    return Ok(json!(false));
                }
                self.kv_put(input)?;
                Ok(json!(true))
            }
            "kv_delete" => self.kv_delete(input),
            _ => Err(HostError::new("unknown", "unknown call")),
        }
    }

    fn watch(&self, method: &str, input: Value) -> Result<Value, HostError> {
        let writer = self.writer.lock().unwrap();
        match method {
            "stream_state" => {
                let active = self.stored("runtime_cf", "watch:turn");
                Ok(json!({
                    "active_stream":writer.as_ref().is_some_and(|id| input["session_id"] == *id),
                    "active_watch":active.is_some_and(|w| w["session"] == input["session_id"] && w["generation"].is_number())
                }))
            }
            "unwatch" => {
                self.unwatches.lock().unwrap().push(input);
                Ok(json!({"cancelled":true}))
            }
            _ => {
                let mut watches = self.watches.lock().unwrap();
                watches.push(input);
                Ok(json!({"generation":watches.len(),"active_writer":*self.racing_writer.lock().unwrap()}))
            }
        }
    }

    fn list_entries(&self, input: Value) -> Result<Value,HostError> {
        let store=self.store.lock().unwrap();
        let entries:Vec<_>=store.iter().filter(|((ns,key),_)|input["namespace"]==*ns && key.starts_with(input["prefix"].as_str().unwrap_or_default()))
           .map(|((_,key),value)|json!({"key":key,"value":value})).collect();
        Ok(json!({"entries":entries}))
    }

    fn kv_get(&self, input: Value) -> Result<Value, HostError> {
        let request: KvGetReq = decode(input)?;
        let store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        let value = store.get(&(request.namespace, request.key)).cloned();
        Ok(json!({ "value": value }))
    }

    fn kv_put(&self, input: Value) -> Result<Value, HostError> {
        let request: KvPutReq = decode(input)?;
        self.store
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert((request.namespace, request.key), request.value);
        Ok(Value::Null)
    }

    fn kv_delete(&self, input: Value) -> Result<Value, HostError> {
        let request: KvDeleteReq = decode(input)?;
        self.store
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&(request.namespace, request.key));
        Ok(Value::Null)
    }

    fn register(&self, input: Value) -> Result<Value, HostError> {
        self.registered
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(input);
        Ok(Value::Null)
    }

    fn set_default(&self, input: Value) -> Result<Value, HostError> {
        let request: SetDefaultRuntimeReq = decode(input)?;
        self.put_state("default", json!(request.runtime_id));
        Ok(Value::Null)
    }

    fn read_env_key(&self, input: Value) -> Result<Value, HostError> {
        let request: ReadEnvKeyReq = decode(input)?;
        let value = self
            .env
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&request.env_var)
            .cloned();
        Ok(json!({ "value": value }))
    }

    fn set_env(&self, key: &str, value: &str) {
        self.env
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(key.to_owned(), value.to_owned());
    }

    fn shell_run(&self, input: Value) -> Result<Value, HostError> {
        let request: ShellRunReq = decode(input)?;
        self.shell_requests
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(request);
        let resp = self
            .shell_responses
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .pop_front()
            .ok_or_else(|| HostError::new("missing", "missing shell response"))?;
        Ok(resp)
    }

    fn http_request(&self, input: Value) -> Result<Value, HostError> {
        self.http_requests
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(input);
        if let Some(next) = self
            .http_responses
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .pop_front()
        {
            return Ok(next);
        }
        take(&self.http)
    }

    fn runtimes_list(&self) -> Value {
        let default = self
            .stored("service.runtimes", "default")
            .unwrap_or(json!("local"));
        let targets: Vec<Value> = self
            .registered()
            .iter()
            .map(|input| input["target"].clone())
            .collect();
        json!({
            "runtimes": targets,
            "default_runtime_id": default
        })
    }

    fn put_state(&self, key: &str, value: Value) {
        self.store
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(("service.runtimes".to_owned(), key.to_owned()), value);
    }

    fn stored(&self, namespace: &str, key: &str) -> Option<Value> {
        self.store
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&(namespace.to_owned(), key.to_owned()))
            .cloned()
    }

    fn config(&self) -> Option<CloudflareConfig> {
        self.stored("runtime_cf", "config")
            .and_then(|value| serde_json::from_value(value).ok())
    }

    fn default_runtime(&self) -> Option<String> {
        self.stored("service.runtimes", "default")
            .and_then(|value| serde_json::from_value(value).ok())
    }

    fn registered(&self) -> Vec<Value> {
        self.registered
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    fn last_registered(&self) -> RegisterRuntimeReq {
        let last = self.registered().pop().expect("registered");
        decode(last).expect("request")
    }

    fn shell_requests(&self) -> Vec<ShellRunReq> {
        self.shell_requests
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    fn http_requests(&self) -> Vec<Value> {
        self.http_requests
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    fn calls(&self) -> Vec<String> {
        self.calls
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    fn emitted(&self) -> Vec<String> {
        self.emitted
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }
}

impl Host for FakeHost {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        self.calls
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(format!("{service}.{method}"));
        if matches!(method, "kv_put" | "kv_compare_put" | "watch" | "replay_session" | "refresh_repos") {
            self.trace.lock().unwrap().push((method.into(), input.clone()));
        }
        let result = self.handle(service, method, input);
        Box::pin(async move { result })
    }

    fn emit<'a>(&'a self, topic: &'a str, data: Value) -> HostFuture<'a, Result<(), HostError>> {
        self.trace.lock().unwrap().push((topic.into(), data));
        self.emitted
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(topic.to_owned());
        Box::pin(async { Ok(()) })
    }
}

fn take(slot: &Mutex<Option<Value>>) -> Result<Value, HostError> {
    slot.lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
        .ok_or_else(|| HostError::new("missing", "missing canned response"))
}

fn block_on<F: Future>(future: F) -> F::Output {
    let mut future = std::pin::pin!(future);
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    loop {
        if let std::task::Poll::Ready(value) = future.as_mut().poll(&mut context) {
            return value;
        }
    }
}

fn decode<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, HostError> {
    serde_json::from_value(value).map_err(|error| HostError::new("decode", error.to_string()))
}

fn worker_url() -> String {
    ["https:", "/", "/nacho-host-cf.acct.workers.dev"].concat()
}

fn shell_ok(stdout: &str) -> Value {
    json!({
        "exit_code": 0,
        "stdout": stdout,
        "stderr": "",
        "timed_out": false
    })
}

fn shell_err(stderr: &str) -> Value {
    json!({
        "exit_code": 1,
        "stdout": "",
        "stderr": stderr,
        "timed_out": false
    })
}

fn config() -> CloudflareConfig {
    CloudflareConfig {
        account: "acct".to_owned(),
        account_id: Some("a".repeat(32)),
        r2: Some(false),
        worker_url: worker_url(),
        device_id: Some("dev_test".into()),
        deployment_id: None,
        api_token: Some("ndev_test".to_owned()),
        observed: None,
        available: None,
        channel: crate::release::default_channel(),
        worker_api: crate::provision::REQUIRED_WORKER_API,
    }
}

fn with_config() -> FakeHost {
    let host = FakeHost::default();
    let value = serde_json::to_value(config()).expect("config");
    host.store
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .insert(("runtime_cf".to_owned(), "config".to_owned()), value);
    host
}

fn with_shell(responses: Vec<Value>) -> FakeHost {
    FakeHost {
        shell_responses: Mutex::new(responses.into()),
        ..FakeHost::default()
    }
}

fn with_http(body: Value) -> FakeHost {
    let host = with_config();
    *host.http.lock().unwrap_or_else(|error| error.into_inner()) =
        Some(json!({ "status": 200, "headers": {}, "body": body.to_string() }));
    host
}

fn dispatch(host: &FakeHost, method: &str, input: Value) -> Result<Value, HostError> {
    block_on(api::dispatch(host, SERVICE, method, input))
}

#[test]
fn attachment_reads_use_the_owner_object_and_keep_logical_session_scope() {
    let host = with_http(json!({"file":{"id":"out"},"bytes_base64":"AA=="}));
    host.store.lock().unwrap().insert(
        ("sessions".into(), "child".into()),
        json!({"id":"child","kind":"subagent","parent_session_id":"parent","title":"Subtask"}),
    );
    let input = json!({"session_id":"child","id":"out"});
    let result = dispatch(&host, "read_attachment", input.clone()).unwrap();
    assert_eq!(result["bytes_base64"], "AA==");
    let requests = host.http_requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let req = &requests[0];
    assert_eq!(req["headers"]["authorization"], "Bearer ndev_test");
    assert_eq!(req["url"], format!("{}/sessions/parent/service/service.tools/read_attachment", worker_url()));
    assert_eq!(serde_json::from_str::<Value>(req["body"].as_str().unwrap()).unwrap(), input);
}

#[test]
fn attachment_links_are_bound_to_the_configured_origin() {
    let path = "/attachments/v1/owner/file/token";
    let url = format!("{}{path}", worker_url());
    let host = with_http(json!({"download_url":url}));
    let req = json!({"session_id":"sess","id":"id"});
    assert_eq!(dispatch(&host, "read_attachment", req.clone()).unwrap()["download_url"], url);
    let host = with_http(json!({"download_url":format!("https://other.invalid{path}")}));
    assert!(dispatch(&host, "read_attachment", req).is_err());
}

#[test]
fn unsafe_attachment_routes_never_send_device_credentials() {
    let host = with_config();
    for session in ["../other", "x/y", "ui", "sandbox-pool", "x?y"] {
        let req = json!({"session_id":session,"id":"file"});
        assert!(dispatch(&host, "read_attachment", req).is_err());
    }
    assert!(host.http_requests.lock().unwrap().is_empty());
}

fn ui_action(host: &FakeHost, action_id: &str) -> UiActionRes {
    let request = json!({
        "surface_id": "runtime",
        "plugin_id": ID,
        "service": SERVICE,
        "action_id": action_id,
        "payload": Value::Null,
    });
    let value = dispatch(host, "ui_action", request).expect("action");
    serde_json::from_value(value).expect("response")
}

fn run_input(session_id: &str) -> Value {
    json!({
        "session_id": session_id,
        "prompt": "push",
        "model_config": { "provider": "p", "model": "m" }
    })
}

fn turn_body(session_id: &str) -> Value {
    json!({
        "session_id": session_id,
        "turn_id": 5,
        "step": 1,
        "phase": { "phase": "completed", "answer": "ok" },
        "steps_executed": 1
    })
}

#[test]
fn mount_without_config_needs_auth() {
    let host = FakeHost::default();
    block_on(api::mount(&host)).expect("mount");
    let request = host.last_registered();
    assert_eq!(request.target.id, RUNTIME_ID);
    assert_eq!(request.target.plugin_id, ID);
    assert_eq!(request.target.service, SERVICE);
    assert_eq!(request.target.label, "Cloud");
    assert_eq!(request.target.icon, "cloud");
    assert_eq!(request.target.priority, 100);
    assert_eq!(request.target.readiness, RuntimeReadiness::NeedsAuth);
    assert_eq!(request.target.status_detail, None);
    assert_eq!(
        request.target.connect_action.as_deref(),
        Some("preview_deploy")
    );
    assert_eq!(
        request.target.disconnect_action.as_deref(),
        Some("sign_out")
    );
}

#[test]
fn mount_with_config_registers_ready() {
    let host = with_config();
    block_on(api::mount(&host)).expect("mount");
    let request = host.last_registered();
    assert_eq!(request.target.readiness, RuntimeReadiness::Ready);
    assert_eq!(
        request.target.status_detail,
        Some("Connected (acct)".to_owned())
    );
    assert!(request.target.inventory.is_some());
}

#[test]
fn preview_deploy_shows_consent_plan_and_cancel_clears_it() {
    let host = FakeHost::default();
    let res = ui_action(&host, "preview_deploy");
    assert!(res.ok);
    let target = host.last_registered().target;
    let plan = target.deploy_plan.expect("deploy plan");
    assert_eq!(plan.confirm_action, "confirm_deploy");
    assert_eq!(plan.resources.len(), 4);
    assert!(plan.resources.iter().any(|r| r.name == "nacho-storage"));
    assert!(!plan.cost_notes.is_empty());
    let cancel = ui_action(&host, "cancel_deploy");
    assert!(cancel.ok);
    assert!(host.last_registered().target.deploy_plan.is_none());
}

#[test]
fn refresh_deployments_filters_only_nacho_resources() {
    let host = with_config();
    *host
        .shell_responses
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = vec![
        identity_response(),
        shell_ok(r#"[{"id":"abc","name":"nacho-host-cf-sandboxcontainer","health":{"instances":{"active":1,"healthy":4}}},{"id":"def","name":"sbx-sandbox"}]"#),
        shell_ok(r#"{"instances":[{"name":"thread-123","state":"running"},{"name":"thread-456","state":"inactive"}]}"#),
        shell_ok(r#"{"buckets":[{"name":"bot-data"},{"name":"nacho-storage"}]}"#),
    ]
    .into();
    let res = ui_action(&host, "refresh_deployments");
    assert!(res.ok);
    let inv = host.last_registered().target.inventory.expect("inventory");
    assert_eq!(inv.active_instances, 1);
    assert_eq!(inv.standby_instances, 4);
    assert_eq!(inv.total_instances, 2);
    assert!(inv.resources.iter().any(|r| r.name == "nacho-host-cf-sandboxcontainer"));
    assert!(inv.resources.iter().any(|r| r.name == "thread-123" && r.status == "running"));
    assert!(inv.resources.iter().any(|r| r.name == "nacho-storage"));
    assert!(!inv.resources.iter().any(|r| r.name == "bot-data"));
    assert!(!inv.resources.iter().any(|r| r.name == "sbx-sandbox"));
}

#[test]
fn sign_out_clears_config_and_resets_default() {
    let host = with_config();
    let response = ui_action(&host, "sign_out");
    assert!(response.ok);
    assert!(host.config().is_none());
    assert_eq!(host.default_runtime(), Some("local".to_owned()));
    assert_eq!(
        host.last_registered().target.readiness,
        RuntimeReadiness::NeedsAuth
    );
}

#[test]
fn run_turn_without_config_requires_sign_in() {
    let host = FakeHost::default();
    let error = dispatch(&host, "run_turn", run_input("s1")).expect_err("error");
    assert_eq!(error.code, "cloudflare_unconfigured");
    assert_eq!(
        error.message,
        "Sign in with Cloudflare or switch this thread to This machine"
    );
}

#[test]
fn run_turn_starts_when_workspace_sync_fails() {
    let host = with_http(turn_body("sync-fail"));
    let value = dispatch(&host, "run_turn", run_input("sync-fail")).expect("turn should start");
    let response: TurnRes = decode(value).expect("turn");
    assert_eq!(response.session_id, "sync-fail");
    let requests = host.http_requests();
    assert!(
        requests
            .iter()
            .any(|req| req["url"].as_str().is_some_and(|url| url.ends_with("/sessions/sync-fail/turn/stream")))
    );
    assert!(
        requests
            .iter()
            .all(|req| !req["url"].as_str().is_some_and(|url| url.contains("/workspace/")))
    );
}

#[test]
fn run_turn_posts_to_worker_and_parses_turn() {
    let host = with_http(turn_body("s9"));
    let value = dispatch(&host, "run_turn", run_input("s9")).expect("turn");
    let response: TurnRes = decode(value).expect("turn");
    assert_eq!(response.session_id, "s9");
    let requests = host.http_requests();
    let request = requests.iter().find(|r| r["method"] == "POST").unwrap();
    let expected = format!("{}/sessions/s9/turn/stream", worker_url());
    assert_eq!(request["url"].as_str(), Some(expected.as_str()));
    assert_eq!(request["headers"]["content-type"], "application/json");
    assert!(request["body"].as_str().expect("body").contains("push"));
    assert!(host.emitted().contains(&topics::UI_UPDATED.to_owned()));
}

#[test]
fn cancel_turn_posts_to_the_worker_loop_service() {
    let host = with_http(Value::Null);
    let value = dispatch(&host, "cancel_turn", json!({ "session_id": "s5" })).expect("cancel");
    assert_eq!(value, Value::Null);
    let requests = host.http_requests();
    assert_eq!(requests[0]["method"], "POST");
    let expected = format!(
        "{}/sessions/s5/service/service.loop/cancel_turn",
        worker_url()
    );
    assert_eq!(requests[0]["url"].as_str(), Some(expected.as_str()));
    assert!(requests[0]["body"].as_str().expect("body").contains("s5"));
}

#[test]
fn cancel_turn_without_config_requires_sign_in() {
    let host = FakeHost::default();
    let error = dispatch(&host, "cancel_turn", json!({ "session_id": "s5" })).expect_err("error");
    assert_eq!(error.code, "cloudflare_unconfigured");
}

#[test]
fn resume_posts_to_resume_endpoint() {
    let host = with_http(turn_body("s2"));
    let input = json!({ "session_id": "s2", "step_budget": 3 });
    let value = dispatch(&host, "resume", input).expect("turn");
    let response: TurnRes = decode(value).expect("turn");
    assert_eq!(response.session_id, "s2");
    let requests = host.http_requests();
    let expected = format!("{}/sessions/s2/resume/stream", worker_url());
    assert_eq!(requests[0]["url"].as_str(), Some(expected.as_str()));
}

#[test]
fn run_turn_auto_resumes_after_durable_object_reset() {
    let host = with_config();
    let reset_sse = format!(
        "data: {}\n\n",
        json!({
            "type": "error",
            "message": "plugin error [storage]: Error: Durable Object reset because its code was updated."
        })
    );
    let done_sse = format!(
        "data: {}\n\n",
        json!({
            "type": "done",
            "turn": turn_body("s-reset")
        })
    );
    *host
        .http_responses
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = vec![
        json!({ "status": 200, "headers": {}, "body": reset_sse }),
        json!({ "status": 200, "headers": {}, "body": done_sse }),
    ]
    .into();
    let value = dispatch(&host, "run_turn", run_input("s-reset")).expect("recovered turn");
    let response: TurnRes = decode(value).expect("turn");
    assert_eq!(response.session_id, "s-reset");
    let requests = host.http_requests();
    let urls: Vec<&str> = requests
        .iter()
        .filter_map(|req| req["url"].as_str())
        .collect();
    assert!(urls.iter().any(|url| url.ends_with("/sessions/s-reset/turn/stream")));
    assert!(urls.iter().any(|url| url.ends_with("/sessions/s-reset/resume/stream")));
}

#[test]
fn run_turn_sends_images_and_leaves_user_event_to_remote_projection() {
    let host = with_http(turn_body("s-img"));
    let input = json!({
        "session_id": "s-img",
        "prompt": "sorry! continue [Image: image.png; ref=img_1]",
        "images": [{
            "id": "img_1",
            "name": "image.png",
            "mime_type": "image/png",
            "size_bytes": 123,
            "data_base64": "AAAA"
        }],
        "model_config": { "provider": "p", "model": "m" }
    });
    let _ = dispatch(&host, "run_turn", input).expect("turn");
    let requests = host.http_requests();
    let turn = requests
        .iter()
        .find(|r| r["url"].as_str().unwrap().ends_with("/turn/stream"))
        .unwrap();
    let body: Value = serde_json::from_str(turn["body"].as_str().unwrap()).unwrap();
    assert_eq!(body["images"][0]["data_base64"], "AAAA");
    assert!(host.appended_events.lock().unwrap().is_empty());
}

#[test]
fn native_manifest_matches_cloudflare_contract() {
    use nacho_kernel::PluginInstance;
    let plugin = RuntimeCloudflareNativePlugin::new();
    let manifest = plugin.describe();
    assert_eq!(manifest.id, ID);
    assert_eq!(manifest.provides, [SERVICE, crate::manifest::UPDATE_SERVICE]);
    assert_eq!(
        manifest.requires,
        vec![
            services::STORAGE.to_owned(),
            services::RUNTIMES.to_owned(),
            services::HTTP.to_owned()
        ]
    );
}

#[test]
fn mount_preserves_unenrolled_configs_and_requires_reconnection_without_sync() {
    for (id, token) in [
        (None, Some("ndev_test")),
        (Some("dev_test"), None),
        (Some("dev_test"), Some("old-token")),
    ] {
        let host = FakeHost::default();
        let saved = CloudflareConfig {
            device_id: id.map(str::to_owned),
            api_token: token.map(str::to_owned),
            ..config()
        };
        block_on(crate::store::put(&host, "runtime_cf", "config", &saved)).unwrap();
        block_on(api::mount(&host)).unwrap();
        let target = host.last_registered().target;
        let detail = "Device enrollment required. Reconnect to enroll this device.";
        assert_eq!(target.readiness, RuntimeReadiness::NeedsAuth);
        assert_eq!(target.status_detail.as_deref(), Some(detail));
        assert_eq!(
            target.connect_action.as_deref(),
            Some("enroll_existing_account")
        );
        assert_eq!(target.connect_label.as_deref(), Some("Reconnect & enroll"));
        assert_eq!(host.stored("runtime_cf", "config"), Some(json!(saved)));
        let error = block_on(api::load_config(&host)).unwrap_err();
        assert_eq!(error.code, "cloudflare_unconfigured");
        assert_eq!(error.message, detail);
        let updates = block_on(crate::managed::dispatch(&host, "list", json!({}))).unwrap();
        assert_eq!(updates[0]["status"], "unavailable");
        assert_eq!(updates[0]["message"], detail);
        assert_eq!(updates[0]["auto_update"], false);
        assert_eq!(updates[0]["can_apply"], false);
        assert!(host.http_requests().is_empty());
        assert!(
            !host
                .calls()
                .iter()
                .any(|call| call.contains("timer.schedule") || call.contains("watch"))
        );
    }
}

#[test]
fn missing_stream_endpoint_does_not_resubmit_a_turn() {
    let host = with_config();
    *host.http.lock().unwrap() = Some(json!({"status":404, "body":"missing"}));
    assert!(dispatch(&host, "run_turn", run_input("missing")).is_err());
    let requests = host.http_requests();
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0]["url"]
            .as_str()
            .unwrap()
            .ends_with("/turn/stream")
    );
}

#[test]
fn turn_status_heals_stale_running_status_when_worker_reports_idle() {
    use nacho_contracts::tools::TurnStatusRes;

    let host = with_config();
    host.store
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(
            ("loop_status".to_owned(), "s-stale".to_owned()),
            json!({
                "running": true,
                "external": true,
                "step": 0,
                "detail": "Starting Mistral Vibe..."
            }),
        );
    *host.http.lock().unwrap_or_else(|e| e.into_inner()) = Some(json!({
        "status": 200,
        "headers": {},
        "body": json!({
            "session_id": "s-stale",
            "running": false,
            "step": 0,
            "detail": Value::Null
        }).to_string()
    }));
    let value = dispatch(&host, "turn_status", json!({ "session_id": "s-stale" })).expect("status");
    let res: TurnStatusRes = decode(value).expect("decode");
    assert!(!res.running);
    let stored = host
        .store
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&("loop_status".to_owned(), "s-stale".to_owned()))
        .cloned()
        .expect("stored status");
    assert_eq!(stored["running"], json!(false));
    let reqs = host.http_requests();
    assert!(
        reqs.iter()
            .any(|r| r["url"].as_str().is_some_and(|u| u.ends_with("/sessions/s-stale/turn/status")))
    );
}

#[test]
fn turn_status_heals_legacy_starting_thread_status_when_worker_reports_idle() {
    use nacho_contracts::tools::TurnStatusRes;

    let host = with_config();
    host.store
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(
            ("loop_status".to_owned(), "s-legacy-start".to_owned()),
            json!({
                "running": true,
                "step": 0,
                "detail": "Starting thread..."
            }),
        );
    *host.http.lock().unwrap_or_else(|e| e.into_inner()) = Some(json!({
        "status": 200,
        "headers": {},
        "body": json!({
            "session_id": "s-legacy-start",
            "running": false,
            "step": 0,
            "detail": Value::Null
        }).to_string()
    }));
    let value =
        dispatch(&host, "turn_status", json!({ "session_id": "s-legacy-start" })).expect("status");
    let res: TurnStatusRes = decode(value).expect("decode");
    assert!(!res.running);
    let stored = host
        .store
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&("loop_status".to_owned(), "s-legacy-start".to_owned()))
        .cloned()
        .expect("stored status");
    assert_eq!(stored["running"], json!(false));
}

#[test]
fn turn_status_idle_avoids_network_probe() {
    use nacho_contracts::tools::TurnStatusRes;

    let host = with_config();
    let value = dispatch(&host, "turn_status", json!({ "session_id": "s-idle" })).expect("status");
    let res: TurnStatusRes = decode(value).expect("decode");
    assert!(!res.running);
    assert!(host.http_requests().is_empty());
}

#[test]
fn active_turn_cancel_sets_flag_and_finish_turn_clears_it() {
    let host = with_config();
    *host.http.lock().unwrap_or_else(|e| e.into_inner()) = Some(json!({
        "status": 200,
        "headers": {},
        "body": "null"
    }));
    let _guard = crate::cancel::begin_local_turn("s-cancel");
    let _ = dispatch(&host, "cancel_turn", json!({ "session_id": "s-cancel" })).expect("cancel");
    assert!(block_on(crate::cancel::is_locally_cancelled(&host, "s-cancel")));
    block_on(crate::api::finish_turn_local(&host, "s-cancel"));
    assert!(!block_on(crate::cancel::is_locally_cancelled(&host, "s-cancel")));
}

#[path = "tests_updates.rs"]
mod tests_updates;

#[path = "tests_pool.rs"]
mod tests_pool;

fn identity_response() -> Value {
    shell_ok(&json!({
        "authenticated":true, "tokenValid":true, "profile":{"name":"default"},
        "accounts":[{"name":"acct", "id":"a".repeat(32)}]
    }).to_string())
}

#[test]
fn only_accept_the_expected_worker_domain() {
    assert_eq!(provision::workers_url(&format!("Uploaded {}/", worker_url())), Some(worker_url()));
    for url in ["https://example.workers.dev", "https://nacho-host-cf.acct.workers.dev.bad",
        "https://nacho-host-cf.a@b.workers.dev", "http://nacho-host-cf.acct.workers.dev"] {
        assert!(provision::workers_url(url).is_none());
    }
}

#[test]
fn unverified_login_output_is_redacted() {
    for response in [shell_ok("signed in SECRET"), shell_err("SECRET")] {
        let host = with_shell(vec![response]);
        let result = dispatch(&host, "discover_account", Value::Null).unwrap();
        assert_eq!(result["status"], "Error");
        assert!(!result.to_string().contains("SECRET"));
        assert!(host.config().is_none());
        assert_eq!(host.shell_requests().len(), 1);
    }
}

#[test]
fn auto_update_never_prompts_or_deploys_with_invalid_auth() {
    for extra in [json!({"tokenValid":null}), json!({"expiresAt":"2020-01-01T00:00:00Z"}),
        json!({"scopes":["workers:read"]}), json!({"profile":{"name":"wrong"}})] {
        let mut payload: Value = serde_json::from_str(identity_response()["stdout"].as_str().unwrap()).unwrap();
        payload.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        let host = with_shell(vec![shell_ok(&payload.to_string())]);
        *host.http.lock().unwrap() =
            Some(json!({"status":200, "body":r#"{"ok":true,"worker_api":6}"#}));
        let saved = config();
        block_on(crate::store::put(&host, "runtime_cf", "config", &saved)).unwrap();
        let result = block_on(crate::update::run_update_worker(&host, false)).unwrap();
        assert!(!result.ok);
        let unchanged = host.config().unwrap();
        assert_eq!(unchanged.worker_api, 6);
        assert_eq!(unchanged.api_token, config().api_token);
        assert_eq!(host.shell_requests().len(), 1);
    }
}

#[test]
fn multi_account_auth_requires_an_explicit_selection() {
    let mut payload: Value = serde_json::from_str(identity_response()["stdout"].as_str().unwrap()).unwrap();
    payload["accounts"].as_array_mut().unwrap().push(json!({"name":"second", "id":"b".repeat(32)}));
    let host = with_shell(vec![shell_ok(&payload.to_string()); 2]);
    assert!(block_on(crate::identity::resolve(&host, None, true)).is_err());
    host.set_env("CLOUDFLARE_ACCOUNT_ID", &"b".repeat(32));
    let selected = block_on(crate::identity::resolve(&host, None, true)).unwrap();
    assert_eq!(selected.name, "second");
    assert!(host.shell_requests().iter().all(|request| request.command.contains("cf auth whoami")));
}

#[test]
fn inventory_uses_verified_worker_even_without_cli_and_never_requests_gc() {
    let host = with_config();
    let health = json!({"ok":true,"worker_api":config().worker_api,"capabilities":["pool_revisions_v1","boat_inventory_v1"]});
    let report = json!({"resources":[{"kind":"saved_snapshot","id":"saved","classification":"pinned","source":"vm"}]});
    *host.http_responses.lock().unwrap() = [health, report]
        .map(|body| json!({"status":200,"body":body.to_string(),"headers":{}}))
        .into();
    let result = ui_action(&host, "refresh_deployments");
    assert!(result.ok);
    let inv = host.last_registered().target.inventory.unwrap();
    assert!(
        inv.resources
            .iter()
            .any(|r| r.kind == "Boat backup" && r.name == "saved" && r.status == "pinned")
    );
    let requests = host.http_requests.lock().unwrap();
    let request = requests.last().unwrap();
    assert_eq!(
        request["url"],
        format!("{}/pool/manage", worker_url().trim_end_matches('/'))
    );
    let body: Value = serde_json::from_str(request["body"].as_str().unwrap()).unwrap();
    assert_eq!(
        body,
        json!({"service":"service.sandbox.boat","method":"inventory","input":null})
    );
}

#[test]
fn post_json_bounds_reads_and_preserves_long_operations() {
    let host = with_http(json!({}));
    for (path, method, timeout) in [
        ("/pool/manage", "list", 60_000),
        ("/pool/manage", "peek_endpoint", 60_000),
        ("/pool/manage", "apply", 600_000),
        ("/sync", "", 60_000),
    ] {
        let _: Value = block_on(api::post_json(
            &host,
            &config(),
            path,
            &json!({"method":method}),
        ))
        .unwrap();
        assert_eq!(host.http_requests().last().unwrap()["timeout_ms"], timeout);
    }
}

#[test]
fn only_auth_failures_suggest_reconnecting() {
    for (status, body, reason) in [
        (401, r#"{"error":"unsupported_pool_operation"}"#, None),
        (403, "", None),
        (403, "Forbidden", None),
        (403, r#"{"error":"unauthorized"}"#, None),
        (403, r#"{"error":"forbidden"}"#, None),
        (403, r#"{"error":"invalid_worker_token"}"#, None),
        (403, r#"{"error":{"code":"AUTH_FAILED"}}"#, None),
        (
            403,
            r#"{"error":"unsupported_pool_operation"}"#,
            Some("unsupported_pool_operation"),
        ),
        (
            403,
            r#"{"error":"use_pool_management"}"#,
            Some("use_pool_management"),
        ),
        (
            403,
            r#"{"error":{"code":"policy_denied"}}"#,
            Some("policy_denied"),
        ),
        (
            403,
            r#"{"message":"invalid_policy"}"#,
            Some("invalid_policy"),
        ),
        (500, r#"{"error":"unauthorized"}"#, Some("unauthorized")),
    ] {
        let host = FakeHost::default();
        *host.http.lock().unwrap() = Some(json!({"status":status,"headers":{},"body":body}));
        let result: Result<Value, _> = block_on(api::post_json(
            &host,
            &config(),
            "/pool/manage",
            &Value::Null,
        ));
        let error = result.unwrap_err();
        assert_eq!(
            error.message.contains("Reconnect Cloudflare"),
            reason.is_none(),
            "{body}"
        );
        assert!(error.message.contains(&status.to_string()));
        if let Some(detail) = reason {
            assert_eq!(error.code, "cloudflare_http");
            assert!(error.message.contains(detail));
        } else {
            assert_eq!(error.code, "cloudflare_auth");
        }
    }
}

#[test]
fn workspace_conflict_response_keeps_domain_code_and_path() {
    let body = json!({
        "error": "plugin error [workspace_conflict]: plugin error [workspace_conflict]: Concurrent workspace edit: src/lib.rs"
    })
    .to_string();
    let error = api::http_status_error("https://worker/sessions/s/workspace/commit", 409, &body);
    assert_eq!(error.code, "workspace_conflict");
    assert!(error.message.contains("Concurrent workspace edit: src/lib.rs"));
    assert!(error.message.contains("reconcile"));
    assert!(!error.message.contains("plugin error"));
}

#[test]
fn bound_portable_project_skips_upload_and_ignores_active_checkout() {
    let host = FakeHost::default();
    block_on(crate::sync::sync_project_workspace(
        &host,
        &config(),
        "portable",
    ))
    .unwrap();
    assert_eq!(
        *host.calls.lock().unwrap(),
        [
            "service.storage.kv_get",
            "service.storage.kv_get",
            "service.projects.get_bound_session_project",
            "service.storage.kv_put"
        ]
    );
}

#[test]
fn started_thread_keeps_its_own_workspace_without_resync() {
    let host = with_config();
    let key = format!(
        "workspace_receipt:{}:started",
        worker_url().trim_end_matches('/')
    );
    host.store.lock().unwrap().insert(
        ("runtime_cf".to_owned(), key),
        json!({
            "revision": "r".repeat(64),
            "parent": "",
            "project": "proj",
            "files": {},
            "deleted_files": []
        }),
    );
    block_on(crate::sync::migrate_initialized_markers(&host)).unwrap();
    host.calls.lock().unwrap().clear();
    block_on(crate::sync::sync_project_workspace(
        &host,
        &config(),
        "started",
    ))
    .unwrap();
    assert_eq!(
        *host.calls.lock().unwrap(),
        ["service.storage.kv_get", "service.storage.kv_get"]
    );
    assert!(host.http_requests().is_empty());
}


#[test]
fn sign_in_opens_compute_sheet_or_falls_back_to_settings_runtimes() {
    let host = FakeHost::default();
    *host.compute_ui_ok.lock().unwrap() = true;
    block_on(api::mount(&host)).expect("mount");
    let registered = host.accounts.lock().unwrap().last().cloned().expect("account");
    assert_eq!(registered["provider"]["scope"], "workspace");
    assert_eq!(registered["provider"]["priority"], 100);
    assert_eq!(registered["provider"]["sign_in_action"], "sign_in");

    let res = ui_action(&host, "sign_in");
    assert!(res.ok);
    assert!(host.last_registered().target.deploy_plan.is_some());
    assert_eq!(
        *host.ui_actions.lock().unwrap(),
        [(
            "service.ui.compute".to_owned(),
            json!({
                "surface_id": ID,
                "plugin_id": ID,
                "service": "service.ui.compute",
                "action_id": "open_provider",
                "payload": { "key": "cloudflare" }
            })
        )]
    );

    let fallback = FakeHost::default();
    let res = ui_action(&fallback, "sign_in");
    assert!(res.ok);
    assert!(fallback.last_registered().target.deploy_plan.is_some());
    assert_eq!(
        *fallback.ui_actions.lock().unwrap(),
        [
            (
                "service.ui.compute".to_owned(),
                json!({
                    "surface_id": ID,
                    "plugin_id": ID,
                    "service": "service.ui.compute",
                    "action_id": "open_provider",
                    "payload": { "key": "cloudflare" }
                })
            ),
            (
                "service.ui.shell".to_owned(),
                json!({
                    "surface_id": ID,
                    "plugin_id": ID,
                    "service": "service.ui.shell",
                    "action_id": "set_view",
                    "payload": { "view": "settings", "tab": "runtimes" }
                })
            ),
        ]
    );
}

#[path="tests_account.rs"]
mod account;

#[test]
fn integration_settings_forward_to_enrolled_worker_settings_route() {
    let host = with_http(json!({
        "connected": false,
        "credential_generation": 2,
        "policy": "ask",
        "policy_revision": 4,
        "capability_version": 1
    }));
    let value = dispatch(
        &host,
        "integration_settings",
        json!({"integration":"github","action":"status","payload":{}}),
    )
    .unwrap();
    let res: IntegrationSettingsRes = decode(value).unwrap();
    assert!(res.ok);
    assert_eq!(res.data.unwrap()["credential_generation"], 2);
    let request = host.http_requests().last().cloned().unwrap();
    assert_eq!(request["method"], "GET");
    assert_eq!(
        request["url"],
        format!("{}/ui/integrations/github", worker_url().trim_end_matches('/'))
    );
    assert_eq!(
        request["headers"]["authorization"],
        "Bearer ndev_test"
    );
    *host.http.lock().unwrap() = Some(json!({
        "status": 409,
        "headers": {},
        "body": json!({"error":"conflict","message":"Cloud GitHub policy changed."}).to_string()
    }));
    let value = dispatch(
        &host,
        "integration_settings",
        json!({"integration":"github","action":"set-policy","payload":{"policy":"ask"}}),
    )
    .unwrap();
    let res: IntegrationSettingsRes = decode(value).unwrap();
    assert!(!res.ok);
    assert!(res.message.unwrap().contains("changed"));
    let request = host.http_requests().last().cloned().unwrap();
    assert_eq!(request["method"], "POST");
    assert_eq!(
        request["url"],
        format!("{}/ui/integrations/github", worker_url().trim_end_matches('/'))
    );
    let body: Value = serde_json::from_str(request["body"].as_str().unwrap()).unwrap();
    assert_eq!(body["action"], "set-policy");
    assert_eq!(body["integration"], "github");
}

#[path="tests_decisions.rs"]
mod decisions;

#[test]
fn github_proxy_forwards_the_versioned_request_using_device_auth() {
    let host = with_http(json!({"status":404,"body":"{}"}));
    let input = json!({
        "integration":"github","action":"api-request",
        "payload":{"method":"GET","relative_path":"/repos/octocat/demo",
                   "expected_generation":4,"expected_policy_revision":7}
    });
    let result = dispatch(&host, "integration_settings", input.clone()).unwrap();
    assert_eq!(result["data"]["status"], 404);
    let req = host.http_requests().pop().unwrap();
    assert_eq!(req["method"], "POST");
    assert_eq!(req["headers"]["authorization"], "Bearer ndev_test");
    assert_eq!(
        serde_json::from_str::<Value>(req["body"].as_str().unwrap()).unwrap(),
        input
    );
}

#[test]
fn github_proxy_is_restricted_to_the_github_plugin() {
    for action in [
        "api-request",
        " API_REQUEST ",
        "sync-hook",
        "pull-hook",
        " Sync_Hook ",
    ] {
        let req = json!({"action": action});
        for caller in [None, Some("other.plugin")] {
            let err =
                crate::api::authorize_proxy(caller, "integration_settings", &req).unwrap_err();
            assert_eq!(err.code, "forbidden_caller");
        }
        assert!(
            crate::api::authorize_proxy(Some("nacho.github"), "integration_settings", &req).is_ok()
        );
    }
}

#[test]
fn disconnected_output_changes_retry_pins_before_deletions() {
    use crate::profile_sync::outputs;
    let host = with_config();
    let namespace = "session_output_changes:cloudflare";
    for (key, holder, release) in [("false", "copy", false), ("true", "child", true)] {
        let job = json!({"root":"parent","session_id":"child","ids":["a".repeat(64)],"holder":holder,"release":release});
        host.store
            .lock()
            .unwrap()
            .insert((namespace.into(), key.into()), job);
    }
    assert!(block_on(outputs::flush(&host, &config())).is_err());
    assert!(host.stored(namespace, "false").is_some());
    assert!(host.stored(namespace, "true").is_some());
    let ok = json!({"status":200,"headers":{},"body":json!({"ok":true}).to_string()});
    *host.http_responses.lock().unwrap() = [ok.clone(), ok].into();
    block_on(outputs::flush(&host, &config())).unwrap();
    let requests = host.http_requests();
    assert_eq!(requests.len(), 3);
    for (index, req) in requests.iter().enumerate() {
        assert_eq!(
            req["url"],
            format!(
                "{}/sessions/parent/service/service.tools/change_attachment_refs",
                worker_url()
            )
        );
        let body: Value = serde_json::from_str(req["body"].as_str().unwrap()).unwrap();
        assert_eq!(body["release"], index == 2);
    }
    assert!(host.stored(namespace, "false").is_none());
    assert!(host.stored(namespace, "true").is_none());
}

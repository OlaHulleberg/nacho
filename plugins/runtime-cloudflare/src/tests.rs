#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, VecDeque};
use std::future::Future;
use std::sync::Mutex;

use nacho_contracts::projects::ShellRunReq;
use nacho_contracts::providers::ReadEnvKeyReq;
use nacho_contracts::runtime::{RegisterRuntimeReq, RuntimeReadiness, SetDefaultRuntimeReq};
use nacho_contracts::services;
use nacho_contracts::storage::{KvDeleteReq, KvGetReq, KvPutReq};
use serde_json::{Value, json};

use crate::api::{self, CloudflareConfig};
use crate::host::{Host, HostError, HostFuture};
use crate::manifest::SERVICE;
use crate::provision;

#[derive(Default)]
pub(crate) struct FakeHost {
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
    pause_http: Mutex<bool>,
    http: Mutex<Option<Value>>,
    http_responses: Mutex<VecDeque<Value>>,
    http_requests: Mutex<Vec<Value>>,
    appended_events: Mutex<Vec<Value>>,
    enable_parallel: Mutex<bool>,
    shell_absent: bool,
    accounts: Mutex<Vec<Value>>,
    ui_actions: Mutex<Vec<(String, Value)>>,
    compute_ui_ok: Mutex<bool>,
}

impl FakeHost {
    fn kernel_status(&self) -> Value {
        let count = *self.active_work.lock().unwrap();
        let mut status = json!({"active_work_count":count, "is_idle":count == 0});
        if self.shell_absent {
            status["active_services"] = json!([services::HTTP]);
        }
        status
    }

    fn handle(&self, service: &str, method: &str, input: Value) -> Result<Value, HostError> {
        match (service, method) {
            (services::PROJECTS, "get_session_project" | "get_bound_session_project") => {
                Self::session_project(&input)
            }
            (services::PROJECTS, "list") => Ok(json!({
                "active_project_id":"local",
                "projects":[{"id":"local","name":"Other","root_path":"/unrelated"}]
            })),
            (services::KERNEL_CONTROL, "status") => Ok(self.kernel_status()),
            (services::KERNEL_CONTROL, "call_parallel") if *self.enable_parallel.lock().unwrap() => {
                self.handle_parallel(input)
            }
            (services::STORAGE, _) => self.handle_storage(method, input),
            (services::FILE_STORE, "read_chunk") => tests_attachments::read_chunk(input),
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
            (services::HTTP, _) => self.handle_http(method, input),
            _ => Err(HostError::new("unknown", "unknown call")),
        }
    }

    fn handle_http(&self, method: &str, input: Value) -> Result<Value, HostError> {
        match method {
            "watch" | "unwatch" | "stream_state" => self.watch(method, input),
            "request" | "request_stream" => self.http_request(input),
            "replay_before" => {
                let before = input["before_seq"].as_u64().unwrap();
                Ok(json!({"floor_seq":before-10,"events":10,"visible":4}))
            }
            "replay_tail" => {
                Ok(json!({"seeded":true,"cursor":input["known_head"],"floor_seq":101,"events":64}))
            }
            "replay_session" => {
                self.replayed.lock().unwrap().push(input["session_id"].as_str().unwrap().into());
                Ok(Value::Null)
            }
            _ => Err(HostError::new("unknown", "unknown HTTP call")),
        }
    }

    fn session_project(input: &Value) -> Result<Value, HostError> {
        let project = match input["session_id"].as_str() {
            Some("repo") => json!({
                "id":"bound","name":"Remote","root_path":"",
                "remote_url":"https://github.com/org/demo","git_branch":"topic"
            }),
            Some("desktop-repo") => json!({
                "id":"bound","name":"Desktop Repo","root_path":"/home/user/demo",
                "remote_url":"https://github.com/org/demo.git","git_branch":"main"
            }),
            Some("portable") => json!({"id":"bound","name":"Remote","root_path":"  "}),
            Some("local") => json!({"id":"local","name":"Local","root_path":"/missing"}),
            Some("sync-fail") => return Err(HostError::new("fs_io", "workspace unreadable")),
            _ => return Err(HostError::new("unknown", "unknown call")),
        };
        Ok(json!({"session_id":input["session_id"],"project":project}))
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
        if let Some(url) = input["url"].as_str()
            && (url.ends_with("/repo/workspace/commit")
                || url.ends_with("/desktop-repo/workspace/commit"))
        {
            let commit: Value = serde_json::from_str(input["body"].as_str().unwrap()).unwrap();
            assert_eq!(commit["origin"], "https://github.com/org/demo.git");
            let expected_branch = if url.ends_with("/desktop-repo/workspace/commit") {
                Value::Null
            } else {
                json!("topic")
            };
            assert_eq!(commit["hydration"]["branch"], expected_branch);
            assert_eq!(commit["manifest"]["files"], json!({}));
            let body = json!({"committed":commit["manifest"]});
            self.http_requests.lock().unwrap().push(input);
            return Ok(json!({"status":200,"headers":{},"body":body.to_string()}));
        }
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
        if service == services::HTTP && *self.pause_http.lock().unwrap() && method != "replay_tail"
        {
            return Box::pin(std::future::pending());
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

fn dispatch(host: &FakeHost, method: &str, input: Value) -> Result<Value, HostError> {
    block_on(api::dispatch(host, SERVICE, method, input, api::caller(true, "")))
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

#[path = "tests_cli.rs"]
mod tests_cli;

#[path = "tests_attachments.rs"]
mod tests_attachments;

#[path = "tests_devices.rs"]
mod tests_devices;

#[path = "tests_decisions.rs"]
mod tests_decisions;

#[path = "tests_updates.rs"]
mod tests_updates;

fn identity_response() -> Value {
    shell_ok(&json!({
        "authenticated":true, "tokenValid":true, "profile":{"name":"default"},
        "accounts":[{"name":"acct", "id":"a".repeat(32)}]
    }).to_string())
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

fn seed_orphaned_cloud_thread(host: &FakeHost, id: &str) {
    let mut store = host.store.lock().unwrap();
    store.insert(
        ("runtime_threads".to_owned(), id.to_owned()),
        json!("cloudflare"),
    );
    store.insert(
        ("loop_status".to_owned(), id.to_owned()),
        json!({"session_id": id, "running": true, "step": 0, "detail": "Running git status"}),
    );
    store.insert(
        ("ui_state".to_owned(), "studio".to_owned()),
        json!({"active_view": "chat", "selected_session_id": id}),
    );
}

#[test]
fn mount_reattaches_turn_watch_for_orphaned_cloud_turn_after_restart() {
    let host = with_config();
    seed_orphaned_cloud_thread(&host, "thread-orphan-restart");
    block_on(api::mount(&host)).unwrap();
    let turn_watch = host
        .watches
        .lock()
        .unwrap()
        .iter()
        .find(|watch| watch["key"] == "turn")
        .cloned()
        .expect("expected turn watch after restart");
    assert_eq!(turn_watch["session_id"], "thread-orphan-restart");
    assert_eq!(
        turn_watch["url"],
        format!("{}/sessions/thread-orphan-restart/turn/stream", worker_url())
    );
}

#[test]
fn hello_adopts_active_orphan_clears_finished_orphan_and_preserves_live_writer() {
    let host = with_config();
    seed_orphaned_cloud_thread(&host, "thread-active");
    {
        let mut store = host.store.lock().unwrap();
        store.insert(
            ("runtime_threads".to_owned(), "thread-finished".to_owned()),
            json!("cloudflare"),
        );
        store.insert(
            ("loop_status".to_owned(), "thread-finished".to_owned()),
            json!({"session_id": "thread-finished", "running": true, "step": 0}),
        );
        store.insert(
            ("runtime_threads".to_owned(), "thread-live".to_owned()),
            json!("cloudflare"),
        );
        store.insert(
            ("loop_status".to_owned(), "thread-live".to_owned()),
            json!({"session_id": "thread-live", "running": true, "step": 0}),
        );
    }
    *host.writer.lock().unwrap() = Some("thread-live".to_owned());
    block_on(api::mount(&host)).unwrap();
    let frame = json!({
        "key": "account",
        "generation": 1,
        "kind": "message",
        "data": json!({"type": "hello", "rev": 1, "active_sessions": ["thread-active"]}).to_string()
    });
    block_on(api::handle_event(
        &host,
        &crate::profile_sync::watch_topic(),
        frame,
    ))
    .unwrap();
    let active = host.stored("loop_status", "thread-active").unwrap();
    assert_eq!(active["running"], true);
    assert_eq!(active["owner"], "remote");
    let finished = host.stored("loop_status", "thread-finished").unwrap();
    assert_eq!(finished["running"], false);
    let live = host.stored("loop_status", "thread-live").unwrap();
    assert_eq!(live["running"], true);
    assert!(live["owner"].is_null());
}

#[test]
fn turn_status_probe_reattaches_when_remote_turn_is_still_running() {
    let host = with_config();
    seed_orphaned_cloud_thread(&host, "thread-probe-reattach");
    *host.http.lock().unwrap() = Some(json!({
        "status": 200,
        "headers": {},
        "body": json!({"session_id": "thread-probe-reattach", "running": true, "step": 2, "detail": "Thinking..."}).to_string()
    }));
    let res = dispatch(
        &host,
        "turn_status",
        json!({"session_id": "thread-probe-reattach"}),
    )
    .unwrap();
    assert_eq!(res["running"], true);
    let status = host.stored("loop_status", "thread-probe-reattach").unwrap();
    assert_eq!(status["owner"], "remote");
    let turn_watch = host
        .watches
        .lock()
        .unwrap()
        .iter()
        .find(|watch| watch["key"] == "turn")
        .cloned()
        .expect("expected turn watch from probe");
    assert_eq!(turn_watch["session_id"], "thread-probe-reattach");
}

#[test]
fn followup_refresh_does_not_poll_while_running() {
    let host = with_config();
    {
        let mut store = host.store.lock().unwrap();
        store.insert(
            ("runtime_cf".to_owned(), "followups:s-queue".to_owned()),
            json!({
                "session_id": "s-queue",
                "paused": false,
                "items": [{ "id": "f1", "mode": "queue", "content": "next" }]
            }),
        );
        store.insert(
            ("loop_status".to_owned(), "s-queue".to_owned()),
            json!({ "session_id": "s-queue", "running": true, "step": 1 }),
        );
    }
    *host.http.lock().unwrap() = Some(json!({
        "status": 200,
        "headers": {},
        "body": json!({
            "session_id": "s-queue",
            "paused": false,
            "items": [{ "id": "f1", "mode": "queue", "content": "next" }]
        }).to_string()
    }));
    block_on(crate::followups_cache::refresh_one(&host, "s-queue"));
    let timers = host.timers.lock().unwrap();
    assert!(timers.is_empty());
}

#[test]
fn followup_apply_error_does_not_poll() {
    let host = with_config();
    *host.http.lock().unwrap() = Some(json!({
        "status": 404,
        "headers": {},
        "body": json!({ "error": { "code": "not_found", "message": "gone" } }).to_string()
    }));
    let err = dispatch(
        &host,
        "followups_apply",
        json!({ "session_id": "s-err", "op": { "op": "set_mode", "id": "f1", "mode": "steer" } }),
    );
    assert!(err.is_err());
    let timers = host.timers.lock().unwrap();
    assert!(timers.is_empty());
}

struct RacingRefreshHost {
    inner: FakeHost,
    session_id: &'static str,
    concurrent_value: Value,
}

impl Host for RacingRefreshHost {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        Box::pin(async move {
            if service == services::HTTP && method == "request" {
                self.inner.store.lock().unwrap().insert(
                    ("runtime_cf".to_owned(), format!("followups:{}", self.session_id)),
                    self.concurrent_value.clone(),
                );
            }
            self.inner.call(service, method, input).await
        })
    }

    fn emit<'a>(&'a self, topic: &'a str, data: Value) -> HostFuture<'a, Result<(), HostError>> {
        self.inner.emit(topic, data)
    }
}

#[test]
fn stale_followup_refresh_cannot_overwrite_newer_apply() {
    let inner = with_config();
    inner.store.lock().unwrap().insert(
        ("runtime_cf".to_owned(), "followups:s-race".to_owned()),
        json!({
            "session_id": "s-race",
            "paused": false,
            "items": [{ "id": "f1", "mode": "queue", "content": "old" }]
        }),
    );
    *inner.http.lock().unwrap() = Some(json!({
        "status": 200,
        "headers": {},
        "body": json!({
            "session_id": "s-race",
            "paused": false,
            "items": []
        }).to_string()
    }));
    let newer = json!({
        "session_id": "s-race",
        "paused": false,
        "items": [{ "id": "f1", "mode": "hold", "content": "old" }]
    });
    let host = RacingRefreshHost {
        inner,
        session_id: "s-race",
        concurrent_value: newer.clone(),
    };
    block_on(crate::followups_cache::refresh_one(&host, "s-race"));
    let stored = host.inner.stored("runtime_cf", "followups:s-race").unwrap();
    assert_eq!(stored, newer);
}

#[test]
fn pending_external_recovery_turn_keeps_local_status_running() {
    let host = with_config();
    {
        let mut store = host.store.lock().unwrap();
        store.insert(
            ("runtime_threads".to_owned(), "thread-recover".to_owned()),
            json!("cloudflare"),
        );
        store.insert(
            ("ui_state".to_owned(), "studio".to_owned()),
            json!({"active_view": "chat", "selected_session_id": "thread-recover"}),
        );
    }
    let turn = nacho_contracts::agent::TurnRes {
        session_id: "thread-recover".to_owned(),
        turn_id: 1,
        step: 1,
        phase: nacho_contracts::agent::LoopPhase::PendingExternal {
            service: "service.acp_remote".to_owned(),
        },
        steps_executed: 1,
        stop: None,
    };
    let done = json!({ "type": "done", "turn": turn });
    *host.http.lock().unwrap() = Some(json!({
        "status": 200,
        "headers": { "x-nacho-replay-caught-up": "1" },
        "body": format!("data: {done}\n\n")
    }));
    let res = dispatch(
        &host,
        "resume",
        json!({"session_id": "thread-recover"}),
    )
    .unwrap();
    let decoded: nacho_contracts::agent::TurnRes = serde_json::from_value(res).unwrap();
    assert!(matches!(
        decoded.phase,
        nacho_contracts::agent::LoopPhase::PendingExternal { .. }
    ));
    let status = host.stored("loop_status", "thread-recover").unwrap();
    assert_eq!(status["running"], true);
    assert_eq!(status["owner"], "remote");
}

#[test]
fn pushed_empty_revision_prevents_stale_resurrection() {
    let host = with_config();
    let fresh = json!({"session_id":"s","rev":12,"items":[],"paused":false});
    block_on(api::handle_event(
        &host,
        nacho_contracts::topics::FOLLOWUPS_UPDATED,
        fresh.clone(),
    ))
    .unwrap();
    let stale = json!({"session_id":"s","rev":11,"items":[{"id":"a","mode":"queue","content":"old"}],"paused":false});
    block_on(crate::followups_cache::push(&host, stale.clone()));
    block_on(crate::followups_cache::store_apply(
        &host,
        &serde_json::from_value(stale).unwrap(),
    ));
    assert_eq!(host.stored("runtime_cf", "followups:s"), Some(fresh));
}

#[test]
fn busy_stream_returns_queued_and_keeps_remote_watch() {
    let host = with_config();
    host.store
        .lock()
        .unwrap()
        .insert(("runtime_threads".into(), "s".into()), json!("cloudflare"));
    host.store.lock().unwrap().insert(
        ("ui_state".into(), "studio".into()),
        json!({"selected_session_id":"s","active_view":"chat"}),
    );
    let state = json!({"session_id":"s","items":[{"id":"a","mode":"steer","content":"go"}],"rev":9,"paused":false});
    *host.http.lock().unwrap() = Some(
        json!({"status":202,"body":json!({"queued":true,"followups":state}).to_string(),"headers":{}}),
    );
    let result=dispatch(&host,"run_turn",json!({"session_id":"s","prompt":"go","queue_if_busy":true,"model_config":{"provider":"p","model":"m"}})).unwrap();
    assert_eq!(result["queued"], true);
    assert_eq!(host.stored("runtime_cf", "followups:s"), Some(state));
    assert!(
        host.watches
            .lock()
            .unwrap()
            .iter()
            .any(|w| w["key"] == "turn")
    );
}

fn queued_host() -> FakeHost {
    let host = with_config();
    host.store.lock().unwrap().insert(
        ("runtime_cf".into(), "followups:queued".into()),
        json!({"session_id":"queued","rev":1,"paused":false,
            "items":[{"id":"f","mode":"queue","content":"next"}]}),
    );
    let empty = json!({"session_id":"queued","rev":2,"paused":false,"items":[]});
    *host.http.lock().unwrap() = Some(json!({"status":200,"headers":{},"body":empty.to_string()}));
    host
}

fn stream_event(host: &FakeHost) {
    block_on(api::handle_event(
        host,
        nacho_contracts::topics::UI_UPDATED,
        json!({"kind":"stream_event","session_id":"queued"}),
    ))
    .unwrap();
    assert!(host.timers.lock().unwrap().is_empty());
}

#[test]
fn legacy_worker_without_followups_push_refreshes_nonempty_queue_on_stream_event() {
    let host = queued_host();
    stream_event(&host);
    assert_eq!(
        host.stored("runtime_cf", "followups:queued").unwrap()["items"],
        json!([])
    );
    stream_event(&host);
    assert_eq!(host.http_requests().len(), 1);
}

#[test]
fn capable_worker_with_followups_push_does_not_http_refresh_on_stream_event() {
    let host = queued_host();
    let mut config = config();
    config.observed = Some(crate::release::Observation {
        capabilities: vec!["followups_push_v1".into()],
        worker_api: config.worker_api,
        release: None,
        observed_at_ms: 0,
        highest_sequence: 0,
        manifest_digest: None,
    });
    host.store
        .lock()
        .unwrap()
        .insert(("runtime_cf".into(), "config".into()), json!(config));
    stream_event(&host);
    assert!(host.http_requests().is_empty());
}

#[test]
fn turn_finish_refreshes_nonempty_queue_and_skips_empty_queue() {
    let host = queued_host();
    for _ in 0..2 {
        let guard = crate::cancel::begin_local_turn("queued");
        block_on(api::finish_local_writer(&host, &config(), "queued", guard));
        assert_eq!(host.http_requests().len(), 1);
        assert_eq!(
            host.stored("runtime_cf", "followups:queued").unwrap()["rev"],
            2
        );
    }
    assert!(host.timers.lock().unwrap().is_empty());
}

#[test]
fn deferred_remote_hint_during_local_writer_reattaches_after_turn_finish() {
    let host = with_config();
    let id = "deferred-turn";
    seed_orphaned_cloud_thread(&host, id);
    host.store.lock().unwrap().insert(
        ("runtime_cf".into(), "watch:account".into()),
        json!({"generation":1,"connected":true,"attempts":0}),
    );
    let guard = crate::cancel::begin_local_turn(id);
    let frame = json!({"type":"changed","session_id":id,"running":true});
    block_on(api::handle_event(
        &host,
        &crate::profile_sync::watch_topic(),
        json!({"key":"account","generation":1,"kind":"message","data":frame.to_string()}),
    ))
    .unwrap();
    let key = format!("remote_pending:{id}");
    assert_eq!(host.stored("runtime_cf", &key), Some(json!(true)));
    assert!(host.watches.lock().unwrap().is_empty());
    block_on(api::finish_local_writer(&host, &config(), id, guard));
    assert_eq!(host.stored("runtime_cf", &key), None);
    assert_eq!(host.stored("loop_status", id).unwrap()["owner"], "remote");
    assert!(
        host.watches
            .lock()
            .unwrap()
            .iter()
            .any(|watch| watch["url"] == format!("{}/sessions/{id}/turn/stream", worker_url()))
    );
}

#[test]
fn store_apply_emits_followups_action_notification_when_state_changes() {
    let host = with_config();
    let applied = serde_json::from_value(json!({
        "session_id":"apply","rev":3,"items":[],"paused":false
    }))
    .unwrap();
    for _ in 0..2 {
        block_on(crate::followups_cache::store_apply(&host, &applied));
    }
    let trace = host.trace.lock().unwrap();
    assert_eq!(
        trace
            .iter()
            .filter(|(topic, data)| topic == nacho_contracts::topics::UI_UPDATED
                && data["action"] == "followups"
                && data["session_id"] == "apply")
            .count(),
        1
    );
}

#[test]
fn backfill_stops_at_visible_target_and_preserves_head() {
    let host = with_config();
    let window = |head| {
        block_on(crate::profile_sync::window::update(
            &host,
            "s",
            Some(head),
            Some(101),
            None,
        ))
        .unwrap()
    };
    window(164);
    assert_eq!(window(100).head_seq, 164);
    let output = dispatch(
        &host,
        "hydrate_before",
        json!({"session_id":"s","before_seq":101,"target_visible":8}),
    )
    .unwrap();
    assert_eq!(
        output,
        json!({"hydrated":true,"head_seq":164,"floor_seq":81})
    );
    assert_eq!(
        host.stored("session_event_sync", "s").unwrap()["floor_seq"],
        81
    );
    let output = dispatch(
        &host,
        "hydrate_before",
        json!({"session_id":"s","before_seq":81,"target_visible":100}),
    )
    .unwrap();
    assert_eq!(output["floor_seq"], 51);
}

#[test]
fn failed_pull_rearms_timer() {
    let host = with_config();
    let topic = "runtime_cloudflare.profile_sync_pull";
    block_on(crate::profile_sync::event(&host, topic, &json!({})));
    assert!(
        host.timers
            .lock()
            .unwrap()
            .iter()
            .any(|timer| timer["topic"] == topic)
    );
}

#[tokio::test(flavor = "current_thread")]
async fn paused_pull_does_not_block_selection_or_its_tail() {
    use nacho_kernel::{PluginInstance, Payload};
    let host = std::sync::Arc::new(with_config());
    *host.pause_http.lock().unwrap() = true;
    let plugin = crate::RuntimeCloudflareNativePlugin::with_workers(host.clone());
    plugin
        .on_event("runtime_cloudflare.profile_sync_pull", Payload::empty())
        .await
        .unwrap();
    tokio::task::yield_now().await;
    assert!(
        host.calls
            .lock()
            .unwrap()
            .iter()
            .any(|m| m.ends_with(".request"))
    );
    seed_orphaned_cloud_thread(&host, "s");
    crate::profile_sync::window::update(&*host, "s", Some(164), None, None)
        .await
        .unwrap();
    let event = Payload::json(&json!({"kind":"state"})).unwrap();
    plugin
        .on_event(nacho_contracts::topics::UI_UPDATED, event)
        .await
        .unwrap();
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    assert_eq!(
        host.stored("session_event_sync", "s").unwrap()["floor_seq"],
        101
    );
    let calls = host.calls.lock().unwrap().clone();
    let tail = calls
        .iter()
        .position(|m| m.ends_with(".replay_tail"))
        .unwrap();
    assert!(calls[tail + 1..].iter().any(|m| m.ends_with(".request")));
    plugin.unmount().await.unwrap();
}

#[test]
fn remote_workspace_capability_and_publication() {
    let host = with_config();
    block_on(api::mount(&host)).unwrap();
    let cap = nacho_contracts::runtime::CAPABILITY_REMOTE_WORKSPACE;
    assert!(
        host.last_registered()
            .target
            .capabilities
            .iter()
            .any(|c| c == cap)
    );
    let host = with_config();
    let head = json!({"committed":null,"pending":null});
    *host.http.lock().unwrap() = Some(json!({"status":200,"headers":{},"body":head.to_string()}));
    for _ in 0..2 {
        block_on(crate::sync::sync_project_workspace(
            &host,
            &config(),
            "repo",
        ))
        .unwrap();
    }
    assert_eq!(host.http_requests().len(), 2);
}

#[test]
fn remote_only_device_joins_existing_cloud_workspace_without_conflict() {
    let host = with_config();
    let existing = json!({
        "committed": {
            "revision": "rev-from-desktop",
            "parent": "",
            "project": "other-device-project",
            "files": {"README.md": {"sha256": "abc123", "size": 6}},
            "deleted_files": []
        },
        "pending": null,
        "origin": "https://github.com/org/demo",
        "hydration": {"branch": "main", "commit": "0123456789abcdef0123456789abcdef01234567"}
    });
    *host.http.lock().unwrap() =
        Some(json!({"status":200,"headers":{},"body":existing.to_string()}));
    for session in ["repo", "portable"] {
        block_on(crate::sync::sync_project_workspace(&host, &config(), session)).unwrap();
    }
    assert_eq!(host.http_requests().len(), 2);
    assert!(
        host.http_requests()
            .iter()
            .all(|req| req["method"] == "GET")
    );
}

#[test]
fn local_upload_failure_does_not_report_success() {
    let host = with_config();
    let sync = |session| {
        block_on(crate::sync::sync_project_workspace(
            &host,
            &config(),
            session,
        ))
    };
    assert_eq!(sync("portable").unwrap_err().code, "workspace_unavailable");
    assert!(sync("repo").is_err());
    assert_eq!(sync("local").unwrap_err().code, "missing");
    let request =
        json!({"session_id":"portable","prompt":"hi","model_config":{"provider":"p","model":"m"}});
    assert_eq!(
        dispatch(&host, "run_turn", request).unwrap_err().code,
        "workspace_unavailable"
    );
}

#[test]
fn desktop_github_project_seeds_remote_only_once_without_local_reads() {
    let host = with_config();
    let head = json!({"committed":null,"pending":null});
    *host.http.lock().unwrap() = Some(json!({"status":200,"headers":{},"body":head.to_string()}));
    for _ in 0..3 {
        block_on(crate::sync::sync_project_workspace(
            &host,
            &config(),
            "desktop-repo",
        ))
        .unwrap();
    }
    assert_eq!(host.http_requests().len(), 2);
    assert!(host.shell_requests.lock().unwrap().is_empty());
    let calls = host.calls.lock().unwrap();
    assert!(!calls.iter().any(|c| c.starts_with("service.fs_local.")));
}

#[test]
fn local_project_does_not_scan_or_overwrite_existing_cloud_workspace() {
    let host = with_config();
    let existing = json!({
        "owner": {"owner_kind": "boat"},
        "committed": null,
        "pending": null
    });
    *host.http.lock().unwrap() =
        Some(json!({"status":200,"headers":{},"body":existing.to_string()}));
    for _ in 0..3 {
        block_on(crate::sync::sync_project_workspace(
            &host,
            &config(),
            "local",
        ))
        .unwrap();
    }
    assert_eq!(host.http_requests().len(), 1);
    assert_eq!(host.http_requests()[0]["method"], "GET");
    assert!(host.shell_requests.lock().unwrap().is_empty());
}

#[test]
fn normalize_github_origin_rejects_credentials_and_non_github_hosts() {
    use crate::workspace::normalize_github_origin;
    assert_eq!(
        normalize_github_origin("https://github.com/org/repo.git").as_deref(),
        Some("https://github.com/org/repo.git")
    );
    assert_eq!(
        normalize_github_origin("git@github.com:org/repo.git").as_deref(),
        Some("https://github.com/org/repo.git")
    );
    assert_eq!(
        normalize_github_origin("ssh://git@github.com/org/repo").as_deref(),
        Some("https://github.com/org/repo.git")
    );
    assert!(normalize_github_origin("https://user:secret@github.com/org/repo.git").is_none());
    assert!(normalize_github_origin("https://github.com/org/repo?token=secret").is_none());
    assert!(normalize_github_origin("https://github.com.evil/org/repo").is_none());
    assert!(normalize_github_origin("http://github.com/org/repo").is_none());
}

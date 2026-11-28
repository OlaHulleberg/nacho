#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Mutex;

use nacho_contracts::agent::TurnRes;
use nacho_contracts::runtime::{
    CloudOnboardingState, RegisterRuntimeReq, RuntimeReadiness, SetDefaultRuntimeReq,
    SetOnboardingReq,
};
use nacho_contracts::services;
use nacho_contracts::storage::{KvGetReq, KvPutReq};
use nacho_contracts::topics;
use nacho_contracts::ui::UiActionRes;
use serde_json::{Value, json};

use crate::api::{self, CloudflareConfig};
use crate::host::{Host, HostError, HostFuture};
use crate::manifest::{ID, RUNTIME_ID, SERVICE};
use crate::native::RuntimeCloudflareNativePlugin;

#[derive(Default)]
struct FakeHost {
    store: Mutex<BTreeMap<(String, String), Value>>,
    calls: Mutex<Vec<String>>,
    emitted: Mutex<Vec<String>>,
    registered: Mutex<Vec<Value>>,
    login: Mutex<Option<Value>>,
    provision: Mutex<Option<Value>>,
    http: Mutex<Option<Value>>,
    http_requests: Mutex<Vec<Value>>,
}

impl FakeHost {
    fn handle(&self, service: &str, method: &str, input: Value) -> Result<Value, HostError> {
        match (service, method) {
            (services::STORAGE, "kv_get") => self.kv_get(input),
            (services::STORAGE, "kv_put") => self.kv_put(input),
            (services::RUNTIMES, "register") => self.register(input),
            (services::RUNTIMES, "set_onboarding") => self.set_onboarding(input),
            (services::RUNTIMES, "set_default") => self.set_default(input),
            (services::RUNTIMES, "list") => Ok(self.runtimes_list()),
            (services::CLOUD_AUTH, "login") => take(&self.login),
            (services::CLOUD_AUTH, "provision") => take(&self.provision),
            (services::HTTP, "request") => self.http_request(input),
            _ => Err(HostError::new("unknown", "unknown call")),
        }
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

    fn register(&self, input: Value) -> Result<Value, HostError> {
        self.registered
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(input);
        Ok(Value::Null)
    }

    fn set_onboarding(&self, input: Value) -> Result<Value, HostError> {
        let request: SetOnboardingReq = decode(input)?;
        let value = serde_json::to_value(request.onboarding)
            .map_err(|error| HostError::new("serialize", error.to_string()))?;
        self.put_state("onboarding", value);
        Ok(Value::Null)
    }

    fn set_default(&self, input: Value) -> Result<Value, HostError> {
        let request: SetDefaultRuntimeReq = decode(input)?;
        self.put_state("default", json!(request.runtime_id));
        Ok(Value::Null)
    }

    fn http_request(&self, input: Value) -> Result<Value, HostError> {
        self.http_requests
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(input);
        take(&self.http)
    }

    fn runtimes_list(&self) -> Value {
        let onboarding = self
            .stored("service.runtimes", "onboarding")
            .unwrap_or(json!({ "state": "unconfigured" }));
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
            "default_runtime_id": default,
            "onboarding": onboarding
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

    fn onboarding(&self) -> Option<CloudOnboardingState> {
        self.stored("service.runtimes", "onboarding")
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
        let result = self.handle(service, method, input);
        Box::pin(async move { result })
    }

    fn emit<'a>(&'a self, topic: &'a str, _data: Value) -> HostFuture<'a, Result<(), HostError>> {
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
    ["https:", "/", "/worker.example"].concat()
}

fn config() -> CloudflareConfig {
    CloudflareConfig {
        account: "acct".to_owned(),
        worker_url: worker_url(),
        api_token: Some("tok-secret".to_owned()),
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

fn with_credentials(login: Value, provision: Value) -> FakeHost {
    FakeHost {
        login: Mutex::new(Some(login)),
        provision: Mutex::new(Some(provision)),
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
    let registered = host.registered();
    let request: RegisterRuntimeReq = decode(registered[0].clone()).expect("request");
    assert_eq!(request.target.id, RUNTIME_ID);
    assert_eq!(request.target.plugin_id, ID);
    assert_eq!(request.target.service, SERVICE);
    assert_eq!(request.target.label, "Cloudflare");
    assert_eq!(request.target.icon, "cloud");
    assert_eq!(request.target.priority, 100);
    assert_eq!(request.target.readiness, RuntimeReadiness::NeedsAuth);
    assert_eq!(request.target.status_detail, None);
}

#[test]
fn mount_with_config_registers_ready_and_onboarding() {
    let host = with_config();
    block_on(api::mount(&host)).expect("mount");
    let registered = host.registered();
    let request: RegisterRuntimeReq = decode(registered[0].clone()).expect("request");
    assert_eq!(request.target.readiness, RuntimeReadiness::Ready);
    assert_eq!(request.target.status_detail, Some("acct".to_owned()));
    assert_eq!(
        host.onboarding(),
        Some(CloudOnboardingState::Connected {
            account: "acct".to_owned()
        })
    );
}

#[test]
fn skip_marks_onboarding_and_selects_local() {
    let host = FakeHost::default();
    let response = ui_action(&host, "skip");
    assert!(response.ok);
    assert_eq!(host.onboarding(), Some(CloudOnboardingState::Skipped));
    assert_eq!(host.default_runtime(), Some("local".to_owned()));
    assert_eq!(host.emitted(), vec![topics::UI_UPDATED.to_owned()]);
}

#[test]
fn reset_onboarding_clears_state() {
    let host = with_config();
    let response = ui_action(&host, "reset_onboarding");
    assert!(response.ok);
    assert_eq!(
        host.onboarding(),
        Some(CloudOnboardingState::Unconfigured)
    );
    assert_eq!(host.emitted(), vec![topics::UI_UPDATED.to_owned()]);
}

#[test]
fn sign_in_connects_target_and_persists_config() {
    let host = with_credentials(
        json!({ "signed_in": true, "account": "acct" }),
        json!({ "ok": true, "account": "acct", "worker_url": worker_url() }),
    );
    let response = ui_action(&host, "sign_in");
    assert!(response.ok);
    assert_eq!(response.message.as_deref(), Some("Connected to Cloudflare"));
    assert_eq!(host.config().map(|item| item.worker_url), Some(worker_url()));
    let registered = host.registered();
    let request: RegisterRuntimeReq = decode(registered.last().expect("registered").clone()).expect("request");
    assert_eq!(request.target.readiness, RuntimeReadiness::Ready);
    assert_eq!(request.target.status_detail, Some("acct".to_owned()));
    assert_eq!(
        host.onboarding(),
        Some(CloudOnboardingState::Connected {
            account: "acct".to_owned()
        })
    );
    assert_eq!(host.default_runtime(), None);
    assert!(host.emitted().contains(&topics::UI_UPDATED.to_owned()));
    assert!(host.calls().contains(&"service.cloud_auth.login".to_owned()));
    assert!(host.calls().contains(&"service.cloud_auth.provision".to_owned()));
}

#[test]
fn sign_in_failure_records_onboarding_error() {
    let host = with_credentials(
        json!({ "signed_in": false, "message": "denied" }),
        json!({ "ok": true }),
    );
    let response = ui_action(&host, "sign_in");
    assert!(!response.ok);
    assert_eq!(response.message.as_deref(), Some("denied"));
    assert_eq!(
        host.onboarding(),
        Some(CloudOnboardingState::Error {
            message: "denied".to_owned()
        })
    );
    assert!(host.registered().is_empty());
}

#[test]
fn provisioning_failure_records_onboarding_error() {
    let host = with_credentials(
        json!({ "signed_in": true }),
        json!({ "ok": false, "message": "quota" }),
    );
    let response = ui_action(&host, "sign_in");
    assert!(!response.ok);
    assert_eq!(response.message.as_deref(), Some("quota"));
    assert_eq!(
        host.onboarding(),
        Some(CloudOnboardingState::Error {
            message: "quota".to_owned()
        })
    );
    assert!(host.config().is_none());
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
fn run_turn_posts_to_worker_and_parses_turn() {
    let host = with_http(turn_body("s9"));
    let value = dispatch(&host, "run_turn", run_input("s9")).expect("turn");
    let response: TurnRes = decode(value).expect("turn");
    assert_eq!(response.session_id, "s9");
    let requests = host.http_requests();
    let request = &requests[0];
    assert_eq!(request["method"], "POST");
    let expected = format!("{}/sessions/s9/turn", worker_url());
    assert_eq!(request["url"].as_str(), Some(expected.as_str()));
    assert_eq!(request["headers"]["content-type"], "application/json");
    assert!(request["body"].as_str().expect("body").contains("push"));
    assert!(host.emitted().contains(&topics::UI_UPDATED.to_owned()));
}

#[test]
fn resume_posts_to_resume_endpoint() {
    let host = with_http(turn_body("s2"));
    let input = json!({ "session_id": "s2", "step_budget": 3 });
    let value = dispatch(&host, "resume", input).expect("turn");
    let response: TurnRes = decode(value).expect("turn");
    assert_eq!(response.session_id, "s2");
    let requests = host.http_requests();
    let expected = format!("{}/sessions/s2/resume", worker_url());
    assert_eq!(requests[0]["url"].as_str(), Some(expected.as_str()));
}

#[test]
fn native_manifest_matches_cloudflare_contract() {
    use nacho_kernel::PluginInstance;
    let plugin = RuntimeCloudflareNativePlugin::new();
    let manifest = plugin.describe();
    assert_eq!(manifest.id, ID);
    assert_eq!(manifest.provides, vec![SERVICE.to_owned()]);
    assert_eq!(
        manifest.requires,
        vec![
            services::STORAGE.to_owned(),
            services::RUNTIMES.to_owned(),
            services::HTTP.to_owned()
        ]
    );
}
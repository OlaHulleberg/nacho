#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Mutex;

use nacho_contracts::runtime::{RuntimeReadiness, RuntimeTarget};
use nacho_contracts::services;
use nacho_contracts::storage::{KvDeleteReq, KvGetReq, KvListReq, KvPutReq};
use serde_json::{Value, json};

use crate::api;
use crate::host::{Host, HostError, HostFuture};
mod attachments;
mod lifecycle;

#[derive(Default)]
struct FakeHost {
    store: Mutex<BTreeMap<(String, String), Value>>,
    calls: Mutex<Vec<String>>,
    emitted: Mutex<Vec<String>>,
    kernel: Mutex<Option<Value>>,
    bindings: Mutex<Vec<Option<Value>>>,
    remote_turn_error: Mutex<Option<HostError>>,
    files: BTreeMap<String, Value>,
}

impl FakeHost {
    fn handle(&self, service: &str, method: &str, input: Value) -> Result<Value, HostError> {
        match (service, method) {
            (services::STORAGE, "kv_get") => self.kv_get(input),
            (services::STORAGE, "kv_put") => self.kv_put(input),
            (services::STORAGE, "kv_delete") => self.kv_delete(input),
            (services::STORAGE, "kv_list") => self.kv_list(input),
            (services::KERNEL_CONTROL, "status") => self.kernel_status(),
            (services::FILE_STORE, _) => self.file_store(method, input),
            ("service.runtime.remote", "hydrate_before") | ("service.runtime.echo", _) => Ok(input),
            ("service.runtime.remote", "pool_operation") => Ok(input),
            ("service.runtime.remote", "run_turn" | "resume") => {
                let override_error = self
                    .remote_turn_error
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .clone();
                Err(override_error.unwrap_or_else(|| {
                    HostError::new("turn_busy", "Already running.")
                }))
            }
            ("service.runtime.local", "run_turn") => {
                self.record_binding(&input);
                Ok(turn_response(input))
            }
            ("service.runtime.local", "resume") => Ok(turn_response(input)),
            ("service.runtime.local" | "service.runtime.remote", "steer") => {
                Ok(json!({ "queued": 1 }))
            }
            (
                "service.runtime.local" | "service.runtime.remote" | services::LOOP,
                "followups_read" | "followups_apply",
            ) => Ok(json!({
                "session_id": input["session_id"],
                "items": [],
                "paused": false
            })),
            ("service.runtime.local" | "service.runtime.remote", "cancel_turn") => Ok(Value::Null),
            ("service.runtime.local" | "service.runtime.remote", "turn_status") => Ok(json!({
                "session_id": input["session_id"],
                "running": service == "service.runtime.remote",
                "step": 0
            })),
            ("service.runtime.remote", "decision_action") => Ok(json!({
                "ok": true,
                "message": "forwarded",
                "data": { "runtime": service, "input": input }
            })),
            (
                "service.runtime.bare",
                "steer" | "followups_read" | "followups_apply" | "cancel_turn"
                | "turn_status",
            ) => Err(HostError::new("unknown_method", "unsupported call")),
            (services::LOOP, "steer") => Ok(json!({ "queued": 2 })),
            (services::LOOP, "cancel_turn") => Ok(Value::Null),
            (services::LOOP, "turn_status") => Ok(json!({
                "session_id": input["session_id"],
                "running": true,
                "step": 0
            })),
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

    fn kv_delete(&self, input: Value) -> Result<Value, HostError> {
        let request: KvDeleteReq = decode(input)?;
        self.store
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&(request.namespace, request.key));
        Ok(Value::Null)
    }

    fn kv_list(&self, input: Value) -> Result<Value, HostError> {
        let request: KvListReq = decode(input)?;
        let store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        let entries: Vec<Value> = store
            .iter()
            .filter(|((namespace, key), _)| {
                namespace == &request.namespace && key.starts_with(&request.prefix)
            })
            .map(|((_, key), value)| json!({ "key": key, "value": value }))
            .collect();
        Ok(json!({ "entries": entries }))
    }

    fn kernel_status(&self) -> Result<Value, HostError> {
        self.kernel
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
            .ok_or_else(|| HostError::new("missing", "kernel control is absent"))
    }

    fn stored(&self, namespace: &str, key: &str) -> Option<Value> {
        self.store
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&(namespace.to_owned(), key.to_owned()))
            .cloned()
    }

    fn record_binding(&self, input: &Value) {
        let session = input
            .get("session_id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let assigned = self
            .store
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&("runtime_threads".to_owned(), session.to_owned()))
            .cloned();
        self.bindings
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(assigned);
    }

    fn calls(&self) -> Vec<String> {
        self.calls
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

fn call(host: &FakeHost, method: &str, input: Value) -> Result<Value, HostError> {
    block_on(api::dispatch(host, services::RUNTIMES, method, input))
}

fn ok(host: &FakeHost, method: &str, input: Value) -> Value {
    call(host, method, input).expect("dispatch")
}

fn target(
    id: &str,
    plugin_id: &str,
    service: &str,
    priority: i32,
    readiness: RuntimeReadiness,
) -> RuntimeTarget {
    RuntimeTarget {
        id: id.to_owned(),
        plugin_id: plugin_id.to_owned(),
        service: service.to_owned(),
        label: id.to_owned(),
        icon: "icon".to_owned(),
        description: "description".to_owned(),
        connection_id: None,
        priority,
        enabled: true,
        readiness,
        status_detail: None,
        connect_action: None,
        connect_label: None,
        disconnect_action: None,
        deploy_plan: None,
        inventory: None,
        capabilities: Vec::new(),
    }
}

fn register(host: &FakeHost, target: RuntimeTarget) {
    let _ = ok(host, "register", json!({ "target": target }));
}

fn turn_response(input: Value) -> Value {
    let session_id = input
        .get("session_id")
        .and_then(Value::as_str)
        .unwrap_or("session")
        .to_owned();
    json!({
        "session_id": session_id,
        "turn_id": 7,
        "step": 1,
        "phase": { "phase": "completed", "answer": "done" },
        "steps_executed": 1
    })
}

#[test]
fn turns_and_steers_preserve_media_fields_from_newer_clients() {
    let audio = json!([{
        "id": "clip", "name": "Voice message", "mime_type": "audio/wav",
        "data_base64": "UklGRg==", "size_bytes": 4, "duration_ms": 1,
        "sample_rate_hz": 16000
    }]);
    for id in ["local", "remote"] {
        let host = FakeHost::default();
        let runtime = target(id, "echo", "service.runtime.echo", 50, RuntimeReadiness::Ready);
        register(&host, runtime);
        let input = json!({
            "session_id": "s", "prompt": "", "model_config": {"provider": "p", "model": "m"},
            "audio": audio, "supports_audio": true, "supports_vision": false,
            "future_media": [{"id": "extra"}]
        });
        assert_eq!(ok(&host, "run_turn", input.clone()), input);
        let steer = json!({"session_id": "s", "content": "", "audio": audio});
        assert_eq!(ok(&host, "steer", steer.clone()), steer);
    }
}

#[test]
fn decision_action_routes_only_to_owning_runtime_and_never_falls_back() {
    let host = FakeHost::default();
    register(
        &host,
        target(
            "local",
            "nacho.runtime.local",
            "service.runtime.local",
            50,
            RuntimeReadiness::Ready,
        ),
    );
    register(
        &host,
        target(
            "remote",
            "nacho.runtime.remote",
            "service.runtime.remote",
            100,
            RuntimeReadiness::Ready,
        ),
    );
    let forwarded = ok(
        &host,
        "decision_action",
        json!({
            "runtime_id": "remote",
            "root_session_id": "s1",
            "decision_id": "dec-1",
            "action_id": "resolve",
            "payload": {"request_id": "dec-1", "action_id": "accept"}
        }),
    );
    assert_eq!(forwarded["ok"], true);
    assert_eq!(forwarded["data"]["runtime"], "service.runtime.remote");
    assert!(
        host.calls()
            .contains(&"service.runtime.remote.decision_action".to_owned())
    );
    let missing = call(
        &host,
        "decision_action",
        json!({
            "runtime_id": "missing",
            "root_session_id": "s1",
            "decision_id": "dec-1",
            "action_id": "resolve",
            "payload": {}
        }),
    )
    .expect_err("unavailable runtime");
    assert_eq!(missing.code, "runtime_unavailable");
    assert!(
        host.calls()
            .iter()
            .filter(|call| call.ends_with(".decision_action"))
            .count()
            == 1
    );
}

#[test]
fn hydrate_before_forwards_window_to_assigned_runtime() {
    let host = FakeHost::default();
    register(
        &host,
        target(
            "remote",
            "nacho.runtime.remote",
            "service.runtime.remote",
            100,
            RuntimeReadiness::Ready,
        ),
    );
    ok(
        &host,
        "set_thread_runtime",
        json!({"session_id":"history","runtime_id":"remote"}),
    );
    let input = json!({"session_id":"history","before_seq":42,"target_visible":12});
    assert_eq!(ok(&host, "hydrate_before", input.clone()), input);
    assert!(
        host.calls()
            .contains(&"service.runtime.remote.hydrate_before".to_owned())
    );
}

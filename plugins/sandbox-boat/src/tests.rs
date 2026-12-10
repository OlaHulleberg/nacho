#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::Mutex;

use nacho_contracts::exec::{ExecBackendHint, ExecRequest};
use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::runtime::{ComputeState, ComputeStatus};
use nacho_contracts::sandbox::{
    RegisterSandboxReq, SandboxExecReq, SandboxExecRes, SandboxProbeRes, SandboxReadiness,
    SandboxSessionReq,
};
use nacho_contracts::services;
use nacho_contracts::storage::{KvDeleteReq, KvGetReq, KvGetRes, KvPutReq};
use nacho_contracts::ui::{UiActionReq, UiActionRes};
use serde_json::{Value, json};

use crate::api;
use crate::host::{Host, HostError, HostFuture, block_on, encode};
use crate::manifest::SERVICE;

#[derive(Default)]
struct FakeHost {
    kv: Mutex<BTreeMap<(String, String), Value>>,
    registered: Mutex<Vec<RegisterSandboxReq>>,
    http_log: Mutex<Vec<(String, String)>>,
    idem_keys: Mutex<Vec<String>>,
    http_status_override: Mutex<Option<(String, u16, String)>>,
}

impl FakeHost {
    fn override_http(&self, path_suffix: &str, status: u16, body: &str) {
        *self.http_status_override.lock().unwrap() =
            Some((path_suffix.to_owned(), status, body.to_owned()));
    }

    fn handle_http(&self, input: Value) -> Result<Value, HostError> {
        let req: HttpRequest = serde_json::from_value(input).unwrap();
        self.http_log
            .lock()
            .unwrap()
            .push((req.method.clone(), req.url.clone()));
        if let Some(key) = req.headers.get("idempotency-key") {
            self.idem_keys.lock().unwrap().push(key.clone());
        }
        if let Some((suffix, status, body)) = self.http_status_override.lock().unwrap().clone()
            && req.url.ends_with(&suffix)
        {
            return encode(&HttpResponse {
                status,
                headers: BTreeMap::new(),
                body,
            });
        }
        let body = if req.url.ends_with("/limits") {
            json!({
                "ok": true,
                "canStart": true,
                "activeSandboxes": 1,
                "maxActiveSandboxes": 100,
                "sandboxPlanKey": "box_20",
                "sandboxPlanDollars": 20,
                "planIncluded": {
                    "vmHours": 555.56,
                    "vmHoursRemaining": 400.0,
                    "periodEnd": "2027-01-01T00:00:00.000Z"
                },
                "starts": {
                    "day": { "limit": 150, "used": 5, "remaining": 145 }
                }
            })
        } else if (req.method == "POST" && req.url.ends_with("/sandboxes"))
            || (req.method == "GET" && req.url.contains("/sandboxes/bx_test_1"))
        {
            json!({
                "ok": true,
                "sandbox": { "id": "bx_test_1", "state": "ready" }
            })
        } else if req.url.ends_with("/commands") {
            json!({
                "ok": true,
                "exitCode": 0,
                "stdout": "hello from boat\n",
                "stderr": "",
                "timedOut": false,
                "startedAt": "2026-12-09T20:00:00Z",
                "finishedAt": "2026-12-09T20:01:00Z"
            })
        } else {
            json!({ "ok": true })
        };
        encode(&HttpResponse {
            status: 200,
            headers: BTreeMap::new(),
            body: body.to_string(),
        })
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
                encode(&KvGetRes { value })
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
            other => Err(HostError::new("unknown_method", other)),
        }
    }
}

impl Host for FakeHost {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        let out = match (service, method) {
            (services::STORAGE, _) => self.handle_storage(method, input),
            (services::HTTP, "request") => self.handle_http(input),
            (services::SANDBOXES, "register") => {
                let req: RegisterSandboxReq = serde_json::from_value(input).unwrap();
                self.registered.lock().unwrap().push(req);
                Ok(Value::Null)
            }
            (services::SANDBOXES, "unregister") => Ok(Value::Null),
            _ => Err(HostError::new("unknown_method", format!("{service}.{method}"))),
        };
        Box::pin(async move { out })
    }

    fn emit<'a>(&'a self, _topic: &'a str, _data: Value) -> HostFuture<'a, Result<(), HostError>> {
        Box::pin(async { Ok(()) })
    }
}

#[test]
fn mount_connect_and_probe_flow() {
    let host = FakeHost::default();
    block_on(api::mount(&host)).unwrap();
    let initial = host.registered.lock().unwrap().last().unwrap().clone();
    assert_eq!(initial.provider.readiness, SandboxReadiness::NeedsAuth);
    assert_eq!(initial.provider.rate_card.vm_rate_multiplier, 0.5);

    let connect: UiActionRes = serde_json::from_value(
        block_on(api::dispatch(
            &host,
            SERVICE,
            "ui_action",
            encode(&UiActionReq {
                surface_id: "nacho.sandbox-registry.settings".to_owned(),
                plugin_id: "nacho.sandbox-boat".to_owned(),
                service: SERVICE.to_owned(),
                action_id: "set_api_key".to_owned(),
                payload: json!({ "api_key": "boat_secret_123" }),
            })
            .unwrap(),
        ))
        .unwrap(),
    )
    .unwrap();
    assert!(connect.ok);
    let ready = host.registered.lock().unwrap().last().unwrap().clone();
    assert_eq!(ready.provider.readiness, SandboxReadiness::Ready);

    let probe: SandboxProbeRes = serde_json::from_value(
        block_on(api::dispatch(&host, SERVICE, "probe_usage", Value::Null)).unwrap(),
    )
    .unwrap();
    assert_eq!(probe.active_instances, 1);
    assert_eq!(probe.remaining_vm_seconds, Some(1_440_000));
    assert_eq!(probe.can_start, Some(true));
}

#[test]
fn exec_meters_small_rate_and_sleeps_cleanly() {
    let host = FakeHost::default();
    let _ = block_on(api::dispatch(
        &host,
        SERVICE,
        "set_api_key",
        json!({ "api_key": "boat_secret_123" }),
    ))
    .unwrap();
    let exec_req = SandboxExecReq {
        exec: ExecRequest {
            session_id: "sess-1".to_owned(),
            code: "echo hello".to_owned(),
            language: "shell".to_owned(),
            workspace_files: BTreeMap::from([("README.md".to_owned(), "hi".to_owned())]),
            backend: ExecBackendHint::Container,
            timeout_ms: 30_000,
            hydration: None,
        },
        cwd: String::new(),
        env_vars: BTreeMap::new(),
        pending_deletes: Vec::new(),
        synced_hashes: BTreeMap::new(),
        now_ms: None,
    };
    let exec_res: SandboxExecRes = serde_json::from_value(
        block_on(api::dispatch(
            &host,
            SERVICE,
            "exec",
            encode(&exec_req).unwrap(),
        ))
        .unwrap(),
    )
    .unwrap();
    assert_eq!(exec_res.result.exit_code, 0);
    assert_eq!(exec_res.result.backend_used, "boat-small");
    assert_eq!(exec_res.usage.active_seconds, 60);
    assert_eq!(exec_res.usage.billed_vm_seconds, 30);

    let slept: ComputeStatus = serde_json::from_value(
        block_on(api::dispatch(
            &host,
            SERVICE,
            "sleep",
            encode(&SandboxSessionReq {
                session_id: "sess-1".to_owned(),
            })
            .unwrap(),
        ))
        .unwrap(),
    )
    .unwrap();
    assert_eq!(slept.state, ComputeState::Sleeping);
}

#[test]
fn maps_payment_required_to_quota_exhausted_for_failover() {
    let host = FakeHost::default();
    let _ = block_on(api::dispatch(
        &host,
        SERVICE,
        "set_api_key",
        json!({ "api_key": "boat_secret_123" }),
    ))
    .unwrap();
    host.override_http("/sandboxes", 402, "plan limit reached");
    let exec_req = SandboxExecReq {
        exec: ExecRequest {
            session_id: "sess-402".to_owned(),
            code: "ls".to_owned(),
            language: "shell".to_owned(),
            workspace_files: BTreeMap::new(),
            backend: ExecBackendHint::Container,
            timeout_ms: 10_000,
            hydration: None,
        },
        cwd: String::new(),
        env_vars: BTreeMap::new(),
        pending_deletes: Vec::new(),
        synced_hashes: BTreeMap::new(),
        now_ms: None,
    };
    let err = block_on(api::dispatch(
        &host,
        SERVICE,
        "exec",
        encode(&exec_req).unwrap(),
    ))
    .unwrap_err();
    assert_eq!(err.code, "sandbox_quota_exhausted");
}

#[test]
fn recreate_after_missing_sandbox_uses_fresh_idempotency_key() {
    let host = FakeHost::default();
    let _ = block_on(api::dispatch(
        &host,
        SERVICE,
        "set_api_key",
        json!({ "api_key": "boat_secret_123" }),
    ))
    .unwrap();
    let exec_req = SandboxExecReq {
        exec: ExecRequest {
            session_id: "sess-recreate".to_owned(),
            code: "echo ok".to_owned(),
            language: "shell".to_owned(),
            workspace_files: BTreeMap::new(),
            backend: ExecBackendHint::Container,
            timeout_ms: 10_000,
            hydration: None,
        },
        cwd: String::new(),
        env_vars: BTreeMap::new(),
        pending_deletes: Vec::new(),
        synced_hashes: BTreeMap::new(),
        now_ms: None,
    };
    let _ = block_on(api::dispatch(&host, SERVICE, "exec", encode(&exec_req).unwrap())).unwrap();
    host.override_http("/sandboxes/bx_test_1", 404, "not found");
    let _ = block_on(api::dispatch(&host, SERVICE, "exec", encode(&exec_req).unwrap())).unwrap();
    let keys = host.idem_keys.lock().unwrap().clone();
    assert_eq!(keys.len(), 2);
    assert_eq!(keys[0], "nacho-sess-recreate-small-g0");
    assert_eq!(keys[1], "nacho-sess-recreate-small-g1");
}

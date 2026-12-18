#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::Mutex;

use nacho_contracts::exec::{ExecBackendHint, ExecRequest, ExecResult};
use nacho_contracts::sandbox::{
    RegisterSandboxReq, SandboxExecReq, SandboxExecRes, SandboxProbeRes, SandboxReadiness,
    SandboxUsageDelta,
};
use nacho_contracts::services;
use nacho_contracts::storage::{KvGetReq, KvGetRes, KvPutReq};
use serde_json::{Value, json};

use crate::api;
use crate::host::{Host, HostError, HostFuture, block_on, encode};
use crate::manifest::{BACKEND_SERVICE, SERVICE};

#[derive(Default)]
struct FakeHost {
    kv: Mutex<BTreeMap<(String, String), Value>>,
    registered: Mutex<Vec<RegisterSandboxReq>>,
    backend_attached: bool,
}

impl Host for FakeHost {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        let out = match (service, method) {
            (services::STORAGE, "kv_get") => {
                let req: KvGetReq = serde_json::from_value(input).unwrap();
                let value = self
                    .kv
                    .lock()
                    .unwrap()
                    .get(&(req.namespace, req.key))
                    .cloned();
                encode(&KvGetRes { value })
            }
            (services::STORAGE, "kv_put") => {
                let req: KvPutReq = serde_json::from_value(input).unwrap();
                self.kv
                    .lock()
                    .unwrap()
                    .insert((req.namespace, req.key), req.value);
                Ok(Value::Null)
            }
            (services::SANDBOXES, "register") => {
                let req: RegisterSandboxReq = serde_json::from_value(input).unwrap();
                self.registered.lock().unwrap().push(req);
                Ok(Value::Null)
            }
            (BACKEND_SERVICE, "is_available") if self.backend_attached => {
                Ok(json!({ "available": true, "detail": "attached" }))
            }
            (BACKEND_SERVICE, "exec") if self.backend_attached => encode(&SandboxExecRes {
                result: ExecResult {
                    stdout: "ok".to_owned(),
                    stderr: String::new(),
                    exit_code: 0,
                    file_changes: BTreeMap::new(),
                    deleted_files: Vec::new(),
                    backend_used: "cf-container".to_owned(),
                    pending: None,
                },
                provider_id: "cloudflare".to_owned(),
                usage: SandboxUsageDelta {
                    active_seconds: 10,
                    ..SandboxUsageDelta::default()
                },
                compute_status: None,
            }),
            _ => Err(HostError::new("service_not_found", service)),
        };
        Box::pin(async move { out })
    }

    fn emit<'a>(&'a self, _topic: &'a str, _data: Value) -> HostFuture<'a, Result<(), HostError>> {
        Box::pin(async { Ok(()) })
    }
}

#[test]
fn registers_cloudflare_five_dollar_plan_meters_and_estimates_usage() {
    let host = FakeHost {
        backend_attached: true,
        ..FakeHost::default()
    };
    block_on(api::mount(&host)).unwrap();
    let reg = host.registered.lock().unwrap().last().unwrap().clone();
    assert_eq!(reg.provider.readiness, SandboxReadiness::Ready);
    assert_eq!(reg.provider.default_budget.included_vcpu_seconds, Some(22_500));
    assert_eq!(reg.provider.default_budget.included_gib_seconds, Some(90_000));
    assert_eq!(reg.provider.default_budget.included_disk_gb_seconds, Some(720_000));
    assert!(!reg.provider.default_budget.allow_overage);

    let exec_req = SandboxExecReq {
        exec: ExecRequest {
            session_id: "s1".to_owned(),
            code: "cargo check".to_owned(),
            language: "shell".to_owned(),
            workspace_files: BTreeMap::new(),
            workspace_deferred: false,
            backend: ExecBackendHint::Container,
            compute_tier: None,
            timeout_ms: 30_000,
            hydration: None,
            logical_session_id: None,
            invocation: None,
            git_handle: None,
        },
        cwd: String::new(),
        env_vars: BTreeMap::new(),
        pending_deletes: Vec::new(),
        synced_hashes: BTreeMap::new(),
        now_ms: None,
        git_handle: None,
    };
    let res: SandboxExecRes = serde_json::from_value(
        block_on(api::dispatch(&host, SERVICE, "exec", encode(&exec_req).unwrap())).unwrap(),
    )
    .unwrap();
    assert_eq!(res.usage.vcpu_seconds, 20);
    assert_eq!(res.usage.gib_seconds, 80);
    assert_eq!(res.usage.disk_gb_seconds, 200);

    let probe: SandboxProbeRes = serde_json::from_value(
        block_on(api::dispatch(&host, SERVICE, "probe_usage", Value::Null)).unwrap(),
    )
    .unwrap();
    assert_eq!(probe.can_start, Some(true));
}

#[test]
fn returns_sandbox_unavailable_when_backend_not_attached() {
    let host = FakeHost::default();
    let exec_req = SandboxExecReq {
        exec: ExecRequest {
            session_id: "s2".to_owned(),
            code: "cargo check".to_owned(),
            language: "shell".to_owned(),
            workspace_files: BTreeMap::new(),
            workspace_deferred: false,
            backend: ExecBackendHint::Container,
            compute_tier: None,
            timeout_ms: 30_000,
            hydration: None,
            logical_session_id: None,
            invocation: None,
            git_handle: None,
        },
        cwd: String::new(),
        env_vars: BTreeMap::new(),
        pending_deletes: Vec::new(),
        synced_hashes: BTreeMap::new(),
        now_ms: None,
        git_handle: None,
    };
    let err = block_on(api::dispatch(&host, SERVICE, "exec", encode(&exec_req).unwrap()))
        .unwrap_err();
    assert_eq!(err.code, "sandbox_unavailable");
}

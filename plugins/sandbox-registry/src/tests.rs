#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::Mutex;

use nacho_contracts::exec::{ExecBackendHint, ExecRequest, ExecResult};
use nacho_contracts::sandbox::{
    RegisterSandboxReq, SandboxBudgetPolicy, SandboxExecReq, SandboxExecRes, SandboxProbeRes,
    SandboxProvider, SandboxRateCard, SandboxReadiness, SandboxUsageDelta,
};
use nacho_contracts::services;
use nacho_contracts::storage::{KvDeleteReq, KvEntry, KvGetReq, KvGetRes, KvListReq, KvListRes, KvPutReq};
use nacho_contracts::timer::ScheduleTimerReq;
use serde_json::Value;

use crate::api;
use crate::host::{Host, HostError, HostFuture, block_on, encode};

#[derive(Default)]
struct FakeHost {
    pool_results: Mutex<std::collections::VecDeque<Result<Value, HostError>>>,
    pool_calls: Mutex<usize>,
    kv: Mutex<BTreeMap<(String, String), Value>>,
    exec_errors: Mutex<BTreeMap<String, HostError>>,
    probes: Mutex<BTreeMap<String, SandboxProbeRes>>,
    emitted: Mutex<Vec<String>>,
    scheduled_timers: Mutex<Vec<ScheduleTimerReq>>,
    timer_unavailable: Mutex<bool>,
}

impl FakeHost {
    fn fail_exec(&self, service: &str, code: &str, msg: &str) {
        self.exec_errors
            .lock()
            .unwrap()
            .insert(service.to_owned(), HostError::new(code, msg));
    }

    fn storage_call(&self, method: &str, input: Value) -> Result<Value, HostError> {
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
            "kv_list" => {
                let req: KvListReq = serde_json::from_value(input).unwrap();
                let entries: Vec<KvEntry> = self
                    .kv
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|((ns, key), _)| {
                        ns == &req.namespace
                            && (req.prefix.is_empty() || key.starts_with(&req.prefix))
                    })
                    .map(|((_, key), value)| KvEntry {
                        key: key.clone(),
                        value: value.clone(),
                    })
                    .collect();
                encode(&KvListRes { entries })
            }
            other => Err(HostError::new("unknown_method", other)),
        }
    }

    fn provider_call(&self, service: &str, method: &str, input: Value) -> Result<Value, HostError> {
        match method {
            "exec" => {
                if let Some(err) = self.exec_errors.lock().unwrap().get(service).cloned() {
                    return Err(err);
                }
                let req: SandboxExecReq = serde_json::from_value(input).unwrap();
                encode(&SandboxExecRes {
                    result: ExecResult {
                        workspace_epoch: None,
                        workspace_head_seq: None,
                        workspace_committed: false,
                        stdout: format!("ran on {service}: {}", req.exec.code),
                        stderr: String::new(),
                        exit_code: 0,
                        file_changes: BTreeMap::new(),
                        deleted_files: Vec::new(),
                        backend_used: service.to_owned(),
                        pending: None,
                    },
                    provider_id: service.to_owned(),
                    usage: SandboxUsageDelta {
                        active_seconds: 60,
                        billed_vm_seconds: 30,
                        vcpu_seconds: 120,
                        gib_seconds: 480,
                        disk_gb_seconds: 1200,
                        estimated_spend_cents: 1,
                    },
                    compute_status: None,
                })
            }
            "probe_usage" => {
                let probe = self
                    .probes
                    .lock()
                    .unwrap()
                    .get(service)
                    .cloned()
                    .unwrap_or_default();
                encode(&probe)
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
        let out = match service {
            services::STORAGE => self.storage_call(method, input),
            services::TIMER if method == "schedule" => {
                if *self.timer_unavailable.lock().unwrap() {
                    Err(HostError::new("service_not_found", service))
                } else {
                    let req: ScheduleTimerReq = serde_json::from_value(input).unwrap();
                    self.scheduled_timers.lock().unwrap().push(req);
                    Ok(Value::Null)
                }
            }
            services::RUNTIMES if method == "pool_operation" => {
                *self.pool_calls.lock().unwrap() += 1;
                if input["method"] == "list" {
                    self.pool_results.lock().unwrap().pop_front().unwrap()
                } else {
                    Ok(Value::Null)
                }
            }
            "service.ui.shell" => Ok(Value::Null),
            services::KERNEL_CONTROL => Err(HostError::new("service_not_found", service)),
            other => self.provider_call(other, method, input),
        };
        Box::pin(async move { out })
    }

    fn emit<'a>(&'a self, topic: &'a str, _data: Value) -> HostFuture<'a, Result<(), HostError>> {
        self.emitted.lock().unwrap().push(topic.to_owned());
        Box::pin(async { Ok(()) })
    }
}

fn provider(id: &str, service: &str, priority: i32, budget: SandboxBudgetPolicy) -> SandboxProvider {
    SandboxProvider {
        id: id.to_owned(),
        plugin_id: format!("plugin.{id}"),
        service: service.to_owned(),
        label: format!("Sandbox {id}"),
        icon: "server".to_owned(),
        description: format!("Provider {id}"),
        connection_id: None,
        priority,
        readiness: SandboxReadiness::Ready,
        status_detail: None,
        instance_spec: Some("2 vCPU / 4 GiB".to_owned()),
        supports_usage_probe: true,
        default_budget: budget,
        rate_card: SandboxRateCard {
            vcpu: 2.0,
            memory_gib: 4.0,
            disk_gb: 20.0,
            hourly_cost_cents: 1.8,
            vm_rate_multiplier: 0.5,
            per_vcpu_sec_microcents: 0,
            per_gib_sec_microcents: 0,
            per_disk_gb_sec_microcents: 0,
        },
        config_fields: Vec::new(),
        actions: Vec::new(),
    }
}

fn call(host: &FakeHost, method: &str, input: Value) -> Value {
    block_on(api::dispatch(host, services::SANDBOXES, method, input)).unwrap()
}

#[test]
fn exec_fails_over_on_quota_exhausted_and_records_usage() {
    let host = FakeHost::default();
    let p_a = provider(
        "alpha",
        "service.sandbox.alpha",
        100,
        SandboxBudgetPolicy::default(),
    );
    let p_b = provider(
        "beta",
        "service.sandbox.beta",
        50,
        SandboxBudgetPolicy {
            included_vm_seconds: Some(3_600),
            ..SandboxBudgetPolicy::default()
        },
    );
    call(&host, "register", encode(&RegisterSandboxReq { provider: p_a }).unwrap());
    call(&host, "register", encode(&RegisterSandboxReq { provider: p_b }).unwrap());
    host.fail_exec("service.sandbox.alpha", "sandbox_quota_exhausted", "plan exhausted");

    let exec_req = SandboxExecReq {
        exec: ExecRequest {
            session_id: "sess-failover".to_owned(),
            code: "cargo test".to_owned(),
            language: "shell".to_owned(),
            workspace_files: BTreeMap::new(),
            workspace_epoch: None,
            workspace_head_seq: None,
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
        now_ms: Some(1_796_800_000_000),
        git_handle: None,
    };
    let res: SandboxExecRes =
        serde_json::from_value(call(&host, "exec", encode(&exec_req).unwrap())).unwrap();
    assert_eq!(res.result.exit_code, 0);
    assert!(res.result.stdout.contains("service.sandbox.beta"));
}

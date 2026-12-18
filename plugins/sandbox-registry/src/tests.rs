#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::Mutex;

use nacho_contracts::exec::{ExecBackendHint, ExecRequest, ExecResult};
use nacho_contracts::sandbox::{
    ListSandboxesRes, ProbeSandboxUsageReq, ProbeSandboxUsageRes, RecordSandboxUsageReq,
    RegisterSandboxReq, SandboxBudgetPolicy, SandboxExecReq, SandboxExecRes, SandboxProbeRes,
    SandboxProvider, SandboxRateCard, SandboxReadiness, SandboxUsageDelta, SelectSandboxReq,
    SelectSandboxRes, UsageSource,
};
use nacho_contracts::services;
use nacho_contracts::storage::{KvDeleteReq, KvEntry, KvGetReq, KvGetRes, KvListReq, KvListRes, KvPutReq};
use nacho_contracts::timer::ScheduleTimerReq;
use nacho_contracts::topics;
use serde_json::{Value, json};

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

    fn set_probe(&self, service: &str, probe: SandboxProbeRes) {
        self.probes
            .lock()
            .unwrap()
            .insert(service.to_owned(), probe);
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

fn call_err(host: &FakeHost, method: &str, input: Value) -> HostError {
    block_on(api::dispatch(host, services::SANDBOXES, method, input)).unwrap_err()
}

#[test]
fn headroom_weighted_balances_sessions_and_keeps_affinity() {
    let host = FakeHost::default();
    let p_a = provider(
        "alpha",
        "service.sandbox.alpha",
        100,
        SandboxBudgetPolicy {
            included_vm_seconds: Some(10_000),
            ..SandboxBudgetPolicy::default()
        },
    );
    let p_b = provider(
        "beta",
        "service.sandbox.beta",
        90,
        SandboxBudgetPolicy {
            included_vm_seconds: Some(10_000),
            ..SandboxBudgetPolicy::default()
        },
    );
    call(&host, "register", encode(&RegisterSandboxReq { provider: p_a }).unwrap());
    call(&host, "register", encode(&RegisterSandboxReq { provider: p_b }).unwrap());

    let s1: SelectSandboxRes = serde_json::from_value(call(
        &host,
        "select",
        encode(&SelectSandboxReq {
            session_id: "sess-1".to_owned(),
            exclude_provider_ids: Vec::new(),
            now_ms: Some(1_796_800_000_000),
        })
        .unwrap(),
    ))
    .unwrap();
    assert_eq!(s1.provider.id, "alpha");

    let s1_again: SelectSandboxRes = serde_json::from_value(call(
        &host,
        "select",
        encode(&SelectSandboxReq {
            session_id: "sess-1".to_owned(),
            exclude_provider_ids: Vec::new(),
            now_ms: Some(1_796_800_000_000),
        })
        .unwrap(),
    ))
    .unwrap();
    assert_eq!(s1_again.provider.id, "alpha");

    let s2: SelectSandboxRes = serde_json::from_value(call(
        &host,
        "select",
        encode(&SelectSandboxReq {
            session_id: "sess-2".to_owned(),
            exclude_provider_ids: Vec::new(),
            now_ms: Some(1_796_800_000_000),
        })
        .unwrap(),
    ))
    .unwrap();
    assert_eq!(s2.provider.id, "beta");
}

#[test]
fn safety_margin_stops_provider_before_overage_and_routes_to_peer() {
    let host = FakeHost::default();
    let p_a = provider(
        "alpha",
        "service.sandbox.alpha",
        100,
        SandboxBudgetPolicy {
            included_vcpu_seconds: Some(1_000),
            included_gib_seconds: Some(1_000),
            safety_margin_pct: 90,
            allow_overage: false,
            ..SandboxBudgetPolicy::default()
        },
    );
    let p_b = provider(
        "beta",
        "service.sandbox.beta",
        50,
        SandboxBudgetPolicy {
            included_vm_seconds: Some(10_000),
            safety_margin_pct: 90,
            allow_overage: false,
            ..SandboxBudgetPolicy::default()
        },
    );
    call(&host, "register", encode(&RegisterSandboxReq { provider: p_a }).unwrap());
    call(&host, "register", encode(&RegisterSandboxReq { provider: p_b }).unwrap());
    call(
        &host,
        "record_usage",
        encode(&RecordSandboxUsageReq {
            provider_id: "alpha".to_owned(),
            delta: SandboxUsageDelta {
                active_seconds: 100,
                billed_vm_seconds: 0,
                vcpu_seconds: 200,
                gib_seconds: 910,
                disk_gb_seconds: 0,
                estimated_spend_cents: 0,
            },
            now_ms: Some(1_796_800_000_000),
            period: None,
        })
        .unwrap(),
    );

    let pick: SelectSandboxRes = serde_json::from_value(call(
        &host,
        "select",
        encode(&SelectSandboxReq {
            session_id: "sess-new".to_owned(),
            exclude_provider_ids: Vec::new(),
            now_ms: Some(1_796_800_000_000),
        })
        .unwrap(),
    ))
    .unwrap();
    assert_eq!(pick.provider.id, "beta");

    let list: ListSandboxesRes = serde_json::from_value(call(&host, "list", Value::Null)).unwrap();
    let alpha = list.providers.iter().find(|v| v.provider.id == "alpha").unwrap();
    assert!(!alpha.eligible);
    assert_eq!(alpha.usage.remaining_included_pct, 9);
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

#[test]
fn probe_usage_reconciles_live_remaining_vm_time() {
    let host = FakeHost::default();
    let p_a = provider(
        "alpha",
        "service.sandbox.alpha",
        100,
        SandboxBudgetPolicy {
            included_vm_seconds: Some(2_000_000),
            safety_margin_pct: 90,
            allow_overage: false,
            ..SandboxBudgetPolicy::default()
        },
    );
    call(&host, "register", encode(&RegisterSandboxReq { provider: p_a }).unwrap());
    host.set_probe(
        "service.sandbox.alpha",
        SandboxProbeRes {
            active_instances: 2,
            included_vm_seconds: Some(2_000_000),
            remaining_vm_seconds: Some(150_000),
            period_end: Some("2027-01-01T00:00:00Z".to_owned()),
            note: Some("7.5% remaining".to_owned()),
            ..SandboxProbeRes::default()
        },
    );

    let probed: ProbeSandboxUsageRes = serde_json::from_value(call(
        &host,
        "probe_usage",
        encode(&ProbeSandboxUsageReq {
            provider_id: None,
            now_ms: Some(1_796_800_000_000),
        })
        .unwrap(),
    ))
    .unwrap();
    assert!(probed.errors.is_empty());
    assert_eq!(probed.checked.len(), 1);
    let view = &probed.checked[0];
    assert_eq!(view.usage.source, UsageSource::Reconciled);
    assert_eq!(view.usage.active_instances, 2);
    assert_eq!(view.usage.remaining_included_pct, 7);
    assert!(!view.eligible);

    let err = call_err(
        &host,
        "select",
        encode(&SelectSandboxReq {
            session_id: "sess-blocked".to_owned(),
            exclude_provider_ids: Vec::new(),
            now_ms: Some(1_796_800_000_000),
        })
        .unwrap(),
    );
    assert_eq!(err.code, "sandbox_budget_exhausted");
}

#[test]
fn preview_usage_is_read_only_and_matches_record_usage() {
    let host = FakeHost::default();
    let req = serde_json::json!({
        "provider_id": "alpha",
        "delta": { "active_seconds": 42 },
        "period": "2035-01"
    });
    let preview = call(&host, "preview_usage", req.clone());
    assert_eq!(preview["active_seconds"], 42);
    assert!(host.kv.lock().unwrap().is_empty());
    assert!(host.emitted.lock().unwrap().is_empty());
    assert_eq!(call(&host, "record_usage", req), preview);
}

#[test]
fn cloud_list_retains_providers_on_timeout_and_reloads_after_mutation() {
    let host = FakeHost::default();
    let provider = provider("alpha", "service.alpha", 100, SandboxBudgetPolicy::default());
    call(&host, "register", encode(&RegisterSandboxReq { provider }).unwrap());
    let snapshot = call(&host, "list", Value::Null);
    assert_eq!(snapshot["providers"][0]["provider"]["id"], "alpha");
    let mut updated = snapshot.clone();
    updated["providers"][0]["provider"]["label"] = json!("Updated");
    block_on(crate::store::put(&host, "runtimes", "default", &"cloud")).unwrap();
    let timeout = HostError::new("call_timeout", "pool_operation timed out");
    host.pool_results.lock().unwrap().extend([
        Ok(snapshot.clone()),
        Err(timeout.clone()),
        Ok(updated.clone()),
        Err(HostError::new("pool_management", "error sending request")),
        Err(timeout.clone()),
    ]);

    assert_eq!(call(&host, "list", Value::Null), snapshot);
    assert_eq!(call(&host, "list", Value::Null), snapshot);
    assert_eq!(host.pool_results.lock().unwrap().len(), 4);
    call(&host, "probe_usage", Value::Null);
    assert_eq!(call(&host, "list", Value::Null), snapshot);
    assert_eq!(host.pool_results.lock().unwrap().len(), 3);
    assert_eq!(call(&host, "list", Value::Null), updated);
    call(&host, "set_budget", json!({"provider_id":"alpha"}));
    assert_eq!(call(&host, "list", Value::Null), updated);
    assert_eq!(host.pool_results.lock().unwrap().len(), 1);
    let targets = json!({"cloud":{"inventory":{"account":"different"}}});
    block_on(crate::store::put(&host, "runtimes", "targets", &targets)).unwrap();
    assert_eq!(call_err(&host, "list", Value::Null), timeout);
}

#[test]
fn cloud_refresh_propagates_denials_and_keeps_the_last_valid_list() {
    let host = FakeHost::default();
    block_on(crate::store::put(&host, "runtimes", "default", &"cloud")).unwrap();
    let snapshot = json!({"providers":[], "period":"2035-01"});
    let denied = HostError::new("access_denied", "network access denied");
    host.pool_results.lock().unwrap().extend([
        Ok(snapshot.clone()),
        Err(denied.clone()),
        Ok(json!({"error":"bad_response"})),
        Err(HostError::new("kernel", "pool_operation timed out")),
    ]);
    let refresh = json!({"force":true});
    assert_eq!(call(&host, "list", Value::Null), snapshot);
    assert_eq!(call_err(&host, "list", refresh.clone()), denied);
    assert_eq!(call_err(&host, "list", refresh.clone()).code, "invalid_response");
    assert_eq!(call(&host, "list", refresh), snapshot);
    assert!(host.pool_results.lock().unwrap().is_empty());
}

fn expire_cloud_cache(host: &FakeHost) {
    let mut kv = host.kv.lock().unwrap();
    let (_, entry) = kv
        .iter_mut()
        .find(|((_, key), _)| key.starts_with("cloud_list:"))
        .unwrap();
    entry["fetched_ms"] = json!(1);
}

fn pop_refresh_timer(host: &FakeHost) -> ScheduleTimerReq {
    let mut timers = host.scheduled_timers.lock().unwrap();
    assert_eq!(timers.len(), 1);
    let timer = timers.remove(0);
    assert_eq!(timer.delay_ms, 10);
    assert_eq!(timer.topic, crate::manifest::REFRESH_CLOUD_LIST_TOPIC);
    timer
}

#[test]
fn cloud_cached_only_swr_returns_stale_and_emits_only_when_changed() {
    let host = FakeHost::default();
    let p = provider("alpha", "service.alpha", 100, SandboxBudgetPolicy::default());
    call(&host, "register", encode(&RegisterSandboxReq { provider: p }).unwrap());
    let snapshot = call(&host, "list", Value::Null);
    let mut updated = snapshot.clone();
    updated["providers"][0]["provider"]["label"] = json!("Updated Alpha");
    block_on(crate::store::put(&host, "runtimes", "default", &"cloud")).unwrap();
    host.pool_results.lock().unwrap().extend([
        Ok(snapshot.clone()),
        Ok(snapshot.clone()),
        Ok(updated.clone()),
    ]);

    assert_eq!(call(&host, "list", Value::Null), snapshot);
    assert_eq!(call(&host, "list", json!({"cached_only": true})), snapshot);
    assert_eq!(*host.pool_calls.lock().unwrap(), 1);
    assert!(host.scheduled_timers.lock().unwrap().is_empty());

    expire_cloud_cache(&host);
    assert_eq!(call(&host, "list", json!({"cached_only": true})), snapshot);
    assert_eq!(*host.pool_calls.lock().unwrap(), 1);
    let timer = pop_refresh_timer(&host);

    host.emitted.lock().unwrap().clear();
    block_on(api::handle_event(&host, &timer.topic, timer.payload)).unwrap();
    assert_eq!(*host.pool_calls.lock().unwrap(), 2);
    assert!(host.emitted.lock().unwrap().is_empty());

    expire_cloud_cache(&host);
    assert_eq!(call(&host, "list", json!({"cached_only": true})), snapshot);
    let timer2 = pop_refresh_timer(&host);
    block_on(api::handle_event(&host, &timer2.topic, timer2.payload)).unwrap();
    assert_eq!(*host.pool_calls.lock().unwrap(), 3);
    assert_eq!(host.emitted.lock().unwrap().as_slice(), [topics::UI_UPDATED]);
    assert_eq!(call(&host, "list", json!({"cached_only": true})), updated);
}

#[test]
fn cloud_cached_only_on_cold_cache_returns_empty_and_schedules_refresh() {
    let host = FakeHost::default();
    block_on(crate::store::put(&host, "runtimes", "default", &"cloud")).unwrap();
    let live = json!({"providers":[], "period":"2035-01"});
    host.pool_results.lock().unwrap().push_back(Ok(live.clone()));

    let cold = call(&host, "list", json!({"cached_only": true}));
    let parsed: ListSandboxesRes = serde_json::from_value(cold).unwrap();
    assert!(parsed.providers.is_empty());
    assert_eq!(*host.pool_calls.lock().unwrap(), 0);
    let timer = pop_refresh_timer(&host);

    block_on(api::handle_event(&host, &timer.topic, timer.payload)).unwrap();
    assert_eq!(*host.pool_calls.lock().unwrap(), 1);
    assert_eq!(host.emitted.lock().unwrap().as_slice(), [topics::UI_UPDATED]);
    assert_eq!(call(&host, "list", json!({"cached_only": true})), live);

    *host.timer_unavailable.lock().unwrap() = true;
    expire_cloud_cache(&host);
    assert_eq!(call(&host, "list", json!({"cached_only": true})), live);
    assert_eq!(*host.pool_calls.lock().unwrap(), 1);
}

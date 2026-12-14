use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::task::{Context, Poll};

use nacho_contracts::acp_remote::{
    AcpAuthState, AcpAuthStatus, AcpDiscoveredCatalog, AcpDiscoveredModel, AcpHarnessAuthReq,
    AcpHarnessAuthSpec, AcpHarnessIntegrations, AcpHarnessProfile, AcpHarnessVersionStatus,
    AcpIntegrationApiSpec, AcpProxyInstalledVersion, AcpProxyModelsBatchItem,
    AcpProxyModelsBatchRes, AcpProxyUsageLimitsBatchItem, AcpProxyUsageLimitsBatchRes,
    AcpProxyUsageLimitsRes, AcpProxyVersionsCheckRes, AcpUsageLimitsProbe, RegisterAcpHarnessReq,
};
use nacho_contracts::agent::ExternalTurnRes;
use nacho_contracts::http::HttpResponse;
use nacho_contracts::llm::ReasoningEffort;
use nacho_contracts::services;
use nacho_contracts::usage::{UsageLimitWindow, UsageLimitsRes, UsageWindowKind};
use serde_json::{Value, json};

use super::*;

struct WaitForFlag(Arc<AtomicBool>);

impl Future for WaitForFlag {
    type Output = ();
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.0.load(Ordering::SeqCst) {
            Poll::Ready(())
        } else {
            cx.waker().wake_by_ref();
            Poll::Pending
        }
    }
}

fn usage_harness(id: &str, label: &str) -> AcpHarnessProfile {
    let mut h = sample_harness();
    h.id = id.to_owned();
    h.label = label.to_owned();
    h.command = id.to_owned();
    h.launch.usage_limits_probe = AcpUsageLimitsProbe::JsonRpcRateLimitsRead {
        args: vec!["limits".to_owned()],
    };
    h
}

fn register_harnesses(host: &FakeHost, harnesses: Vec<AcpHarnessProfile>) {
    for harness in harnesses {
        block_on(api::dispatch(
            host,
            services::ACP_REMOTE,
            "register_harness",
            encode(&RegisterAcpHarnessReq { harness }).unwrap(),
        ))
        .unwrap();
    }
}

fn sample_window(id: &str, used_percent: f64) -> UsageLimitWindow {
    UsageLimitWindow {
        id: id.to_owned(),
        kind: UsageWindowKind::Session,
        label: id.to_owned(),
        used_percent,
        window_duration_mins: Some(300),
        resets_at_ms: None,
    }
}

fn sample_usage_batch_res() -> AcpProxyUsageLimitsBatchRes {
    AcpProxyUsageLimitsBatchRes {
        items: vec![
            AcpProxyUsageLimitsBatchItem {
                harness_id: "alpha".to_owned(),
                result: Some(AcpProxyUsageLimitsRes {
                    plan: Some("pro".to_owned()),
                    banked_resets: None,
                    windows: vec![sample_window("5h", 42.0)],
                    detail: None,
                }),
                error: None,
            },
            AcpProxyUsageLimitsBatchItem {
                harness_id: "beta".to_owned(),
                result: None,
                error: Some("beta quota unavailable".to_owned()),
            },
        ],
    }
}

#[test]
fn read_usage_limits_uses_batch_forwards_force_and_retries_stale_endpoint() {
    let host = setup_ephemeral_host();
    register_harnesses(
        &host,
        vec![usage_harness("alpha", "Alpha"), usage_harness("beta", "Beta")],
    );
    *host.fail_stale_proxy_once.lock().unwrap() = true;
    set_json_resp(
        &host.usage_batch_response,
        serde_json::to_string(&sample_usage_batch_res()).unwrap(),
    );
    host.http_requests.lock().unwrap().clear();
    let res: UsageLimitsRes = serde_json::from_value(
        block_on(api::dispatch(
            &host,
            services::ACP_REMOTE,
            "read_usage_limits",
            json!({ "force": true }),
        ))
        .unwrap(),
    )
    .unwrap();
    assert_eq!(res.snapshots.len(), 2);
    assert_eq!(res.snapshots[0].source_id, "acp_alpha");
    assert_eq!(res.snapshots[0].plan.as_deref(), Some("pro"));
    assert_eq!(res.snapshots[0].windows[0].used_percent, 42.0);
    assert_eq!(res.snapshots[1].source_id, "acp_beta");
    assert_eq!(
        res.snapshots[1].detail.as_deref(),
        Some("beta quota unavailable")
    );
    assert_eq!(*host.ensure_refresh_flags.lock().unwrap(), vec![false, true]);
    let reqs = host.http_requests.lock().unwrap();
    let batch_reqs: Vec<_> = reqs
        .iter()
        .filter(|(u, _)| u.ends_with("/v1/usage/limits/batch"))
        .collect();
    assert_eq!(batch_reqs.len(), 2);
    assert_eq!(batch_reqs[1].1.as_ref().unwrap()["force"], true);
    assert!(reqs.iter().all(|(u, _)| !u.ends_with("/v1/usage/limits")));
}

struct BarrierUsageHost {
    inner: FakeHost,
    beta_started: Arc<AtomicBool>,
    single_calls: Arc<AtomicUsize>,
}

impl Host for BarrierUsageHost {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        if service == services::HTTP && method == "request" {
            let url = input["url"].as_str().unwrap_or_default().to_owned();
            let body: Value = input["body"]
                .as_str()
                .and_then(|s| serde_json::from_str(s).ok())
                .unwrap_or(Value::Null);
            if url.ends_with("/v1/usage/limits") {
                self.single_calls.fetch_add(1, Ordering::SeqCst);
                let id = body["harness"]["id"].as_str().unwrap_or_default().to_owned();
                if id == "beta" {
                    self.beta_started.store(true, Ordering::SeqCst);
                    return self.inner.call(service, method, input);
                }
                if id == "alpha" {
                    let flag = self.beta_started.clone();
                    return Box::pin(async move {
                        WaitForFlag(flag).await;
                        self.inner.call(service, method, input).await
                    });
                }
            }
        }
        self.inner.call(service, method, input)
    }

    fn emit<'a>(&'a self, topic: &'a str, data: Value) -> HostFuture<'a, Result<(), HostError>> {
        self.inner.emit(topic, data)
    }
}

#[test]
fn read_usage_limits_falls_back_concurrently_on_404() {
    let inner = setup_configured_host();
    register_harnesses(
        &inner,
        vec![usage_harness("alpha", "Alpha"), usage_harness("beta", "Beta")],
    );
    *inner.usage_batch_response.lock().unwrap() = Some(HttpResponse {
        status: 404,
        headers: BTreeMap::new(),
        body: "not found".to_owned(),
    });
    set_json_resp(
        &inner.usage_single_response,
        serde_json::to_string(&AcpProxyUsageLimitsRes {
            plan: Some("legacy".to_owned()),
            banked_resets: None,
            windows: vec![sample_window("5h", 15.0)],
            detail: None,
        })
        .unwrap(),
    );
    let host = BarrierUsageHost {
        inner,
        beta_started: Arc::new(AtomicBool::new(false)),
        single_calls: Arc::new(AtomicUsize::new(0)),
    };
    let res: UsageLimitsRes = serde_json::from_value(
        block_on(api::dispatch(
            &host,
            services::ACP_REMOTE,
            "read_usage_limits",
            json!({ "force": true }),
        ))
        .unwrap(),
    )
    .unwrap();
    assert_eq!(res.snapshots.len(), 2);
    assert!(host.beta_started.load(Ordering::SeqCst));
    assert_eq!(host.single_calls.load(Ordering::SeqCst), 2);
    assert!(res.snapshots.iter().all(|s| s.plan.as_deref() == Some("legacy")));
}

fn sample_batch_models_response() -> AcpProxyModelsBatchRes {
    AcpProxyModelsBatchRes {
        items: vec![
            AcpProxyModelsBatchItem {
                harness_id: "alpha".to_owned(),
                result: Some(AcpDiscoveredCatalog {
                    models: vec![AcpDiscoveredModel {
                        id: "alpha-1".to_owned(),
                        label: "Alpha One".to_owned(),
                        reasoning_levels: vec![ReasoningEffort::High],
                    }],
                    ..AcpDiscoveredCatalog::default()
                }),
                error: None,
            },
            AcpProxyModelsBatchItem {
                harness_id: "beta".to_owned(),
                result: None,
                error: Some("beta cli failed".to_owned()),
            },
        ],
    }
}

#[test]
fn list_models_batch_matches_providers_schema_updates_cache_and_isolates_errors() {
    let host = setup_ephemeral_host();
    let mut a = sample_harness();
    a.id = "alpha".to_owned();
    let mut b = sample_harness();
    b.id = "beta".to_owned();
    register_harnesses(&host, vec![a, b]);
    *host.fail_stale_proxy_once.lock().unwrap() = true;
    set_json_resp(
        &host.models_batch_response,
        serde_json::to_string(&sample_batch_models_response()).unwrap(),
    );
    host.http_requests.lock().unwrap().clear();
    let req = json!({
        "items": [
            {"provider_id": "acp_alpha", "protocol": "acp:alpha", "base_url": "", "api_key": null},
            {"provider_id": "acp_beta", "protocol": "acp:beta", "base_url": "", "api_key": null},
            {"provider_id": "acp_missing", "protocol": "acp:missing", "base_url": "", "api_key": null}
        ],
        "force": true
    });
    let res = block_on(api::dispatch(&host, services::ACP_REMOTE, "list_models_batch", req))
        .unwrap();
    let items = res["items"].as_array().unwrap();
    assert_eq!(items.len(), 3);
    assert_eq!(items[0]["provider_id"], "acp_alpha");
    assert_eq!(items[0]["models"], json!(["alpha-1"]));
    assert_eq!(items[0]["model_labels"]["alpha-1"], "Alpha One");
    assert_eq!(items[0]["reasoning_levels"]["alpha-1"], json!(["high"]));
    assert_eq!(items[0]["vision"]["alpha-1"], true);
    assert!(items[0]["error"].is_null());
    assert_eq!(items[1]["provider_id"], "acp_beta");
    assert_eq!(items[1]["error"], "beta cli failed");
    assert_eq!(items[2]["provider_id"], "acp_missing");
    assert!(items[2]["error"].as_str().unwrap().contains("missing"));
    assert_eq!(*host.ensure_refresh_flags.lock().unwrap(), vec![false, true]);
    let cached = block_on(crate::models::load_cached_catalog(&host, "custom", "alpha")).unwrap();
    assert_eq!(cached.models[0].id, "alpha-1");
}

#[test]
fn list_models_batch_falls_back_to_v1_models_on_404() {
    let host = setup_configured_host();
    let mut a = sample_harness();
    a.id = "alpha".to_owned();
    let mut b = sample_harness();
    b.id = "beta".to_owned();
    register_harnesses(&host, vec![a, b]);
    *host.models_batch_response.lock().unwrap() = Some(HttpResponse {
        status: 404,
        headers: BTreeMap::new(),
        body: "not found".to_owned(),
    });
    set_json_resp(
        &host.models_response,
        serde_json::to_string(&single_model_catalog("legacy-m", "Legacy M")).unwrap(),
    );
    host.http_requests.lock().unwrap().clear();
    let req = json!({
        "items": [
            {"provider_id": "acp_alpha", "protocol": "acp:alpha", "base_url": "", "api_key": null},
            {"provider_id": "acp_beta", "protocol": "acp:beta", "base_url": "", "api_key": null}
        ],
        "force": true
    });
    let res = block_on(api::dispatch(&host, services::ACP_REMOTE, "list_models_batch", req))
        .unwrap();
    let items = res["items"].as_array().unwrap();
    assert_eq!(items[0]["models"], json!(["legacy-m"]));
    assert_eq!(items[1]["models"], json!(["legacy-m"]));
    let reqs = host.http_requests.lock().unwrap();
    let single_calls: Vec<_> = reqs
        .iter()
        .filter(|(u, _)| u.ends_with("/v1/models"))
        .collect();
    assert_eq!(single_calls.len(), 2);
    assert_eq!(single_calls[0].1.as_ref().unwrap()["force"], true);
}

fn setup_signed_in_auth_and_multi_host() -> FakeHost {
    let host = setup_configured_host();
    let mut multi = sample_harness();
    multi.id = "multi".to_owned();
    multi.auth = Some(AcpHarnessAuthSpec {
        integration_api: Some(AcpIntegrationApiSpec::default()),
        ..AcpHarnessAuthSpec::default()
    });
    register_harnesses(&host, vec![multi]);
    for id in ["demo-cli", "multi"] {
        block_on(crate::auth::save_cached_status(
            &host,
            &AcpAuthStatus {
                harness_id: id.to_owned(),
                host_id: "http".to_owned(),
                state: AcpAuthState::SignedIn,
                identity: Some("user@test".to_owned()),
                detail: None,
                checked_at_ms: Some(crate::updates::now_epoch_ms()),
            },
        ))
        .unwrap();
        block_on(crate::models::save_cached_catalog(
            &host,
            "http",
            id,
            &single_model_catalog("cached-model", "Cached"),
        ))
        .unwrap();
    }
    set_json_resp(
        &host.auth_response,
        serde_json::to_string(&AcpAuthStatus {
            harness_id: "demo-cli".to_owned(),
            host_id: "http".to_owned(),
            state: AcpAuthState::SignedIn,
            identity: Some("user@test".to_owned()),
            detail: None,
            checked_at_ms: None,
        })
        .unwrap(),
    );
    host.http_requests.lock().unwrap().clear();
    host
}

fn model_requests(host: &FakeHost) -> Vec<(String, Option<Value>)> {
    host.http_requests
        .lock()
        .unwrap()
        .iter()
        .filter(|(u, _)| u.ends_with("/v1/models"))
        .cloned()
        .collect()
}

#[test]
fn auth_status_and_list_integrations_skip_model_refresh_when_signed_in_with_catalog() {
    let host = setup_signed_in_auth_and_multi_host();
    let _ = block_on(api::dispatch(
        &host,
        services::ACP_REMOTE,
        "auth_status",
        encode(&AcpHarnessAuthReq {
            harness_id: "demo-cli".to_owned(),
        })
        .unwrap(),
    ))
    .unwrap();
    let _ = block_on(api::dispatch(
        &host,
        services::ACP_REMOTE,
        "list_integrations",
        encode(&AcpHarnessAuthReq {
            harness_id: "multi".to_owned(),
        })
        .unwrap(),
    ))
    .unwrap();
    assert_eq!(model_requests(&host).len(), 0);

    block_on(crate::models::clear_cached_catalog(&host, "http", "demo-cli"));
    let _ = block_on(api::dispatch(
        &host,
        services::ACP_REMOTE,
        "auth_status",
        encode(&AcpHarnessAuthReq {
            harness_id: "demo-cli".to_owned(),
        })
        .unwrap(),
    ))
    .unwrap();
    assert_eq!(model_requests(&host).len(), 1);

    let _ = block_on(api::dispatch(
        &host,
        services::ACP_REMOTE,
        "connect_integration_key",
        json!({"harness_id":"multi","integration_id":"openai","key":"k"}),
    ))
    .unwrap();
    let reqs = model_requests(&host);
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[1].1.as_ref().unwrap()["force"], true);
}

struct BarrierVersionsHost {
    inner: FakeHost,
    upstream_b_started: Arc<AtomicBool>,
    proxy_started: Arc<AtomicBool>,
    latest_kv_puts: Arc<AtomicUsize>,
}

impl Host for BarrierVersionsHost {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        if service == services::STORAGE
            && method == "kv_put"
            && input["key"] == "latest_versions"
        {
            self.latest_kv_puts.fetch_add(1, Ordering::SeqCst);
        }
        if service == services::HTTP && method == "request" {
            let url = input["url"].as_str().unwrap_or_default().to_owned();
            if url.ends_with("/v1/versions/check") {
                self.proxy_started.store(true, Ordering::SeqCst);
                return self.inner.call(service, method, input);
            }
            if url.ends_with("/latest-b") {
                self.upstream_b_started.store(true, Ordering::SeqCst);
                let flag = self.proxy_started.clone();
                return Box::pin(async move {
                    WaitForFlag(flag).await;
                    self.inner.call(service, method, input).await
                });
            }
            if url.ends_with("/latest-a") {
                let flag = self.upstream_b_started.clone();
                return Box::pin(async move {
                    WaitForFlag(flag).await;
                    self.inner.call(service, method, input).await
                });
            }
        }
        self.inner.call(service, method, input)
    }

    fn emit<'a>(&'a self, topic: &'a str, data: Value) -> HostFuture<'a, Result<(), HostError>> {
        self.inner.emit(topic, data)
    }
}

#[test]
fn check_versions_runs_upstream_fetches_and_proxy_probe_concurrently() {
    let inner = setup_configured_host();
    let mut a = updatable_harness("cli-a", "CLI A");
    a.update.as_mut().unwrap().latest_source = Some(
        nacho_contracts::acp_remote::AcpLatestVersionSource::JsonHttp {
            url: "https://upstream.example.com/latest-a".to_owned(),
            pointer: "/version".to_owned(),
        },
    );
    let mut b = updatable_harness("cli-b", "CLI B");
    b.update.as_mut().unwrap().latest_source = Some(
        nacho_contracts::acp_remote::AcpLatestVersionSource::JsonHttp {
            url: "https://upstream.example.com/latest-b".to_owned(),
            pointer: "/version".to_owned(),
        },
    );
    register_harnesses(&inner, vec![a, b]);
    set_json_resp(&inner.upstream_response, r#"{"version":"2.0.0"}"#.to_owned());
    set_json_resp(
        &inner.versions_response,
        serde_json::to_string(&AcpProxyVersionsCheckRes {
            versions: vec![
                AcpProxyInstalledVersion {
                    harness_id: "cli-a".to_owned(),
                    installed: true,
                    version: Some("1.0.0".to_owned()),
                    detail: None,
                },
                AcpProxyInstalledVersion {
                    harness_id: "cli-b".to_owned(),
                    installed: true,
                    version: Some("2.0.0".to_owned()),
                    detail: None,
                },
            ],
        })
        .unwrap(),
    );
    let host = BarrierVersionsHost {
        inner,
        upstream_b_started: Arc::new(AtomicBool::new(false)),
        proxy_started: Arc::new(AtomicBool::new(false)),
        latest_kv_puts: Arc::new(AtomicUsize::new(0)),
    };
    let statuses: Vec<AcpHarnessVersionStatus> = serde_json::from_value(
        block_on(api::dispatch(
            &host,
            services::ACP_REMOTE,
            "check_versions",
            json!({ "force": true }),
        ))
        .unwrap(),
    )
    .unwrap();
    assert_eq!(statuses.len(), 2);
    assert!(host.upstream_b_started.load(Ordering::SeqCst));
    assert!(host.proxy_started.load(Ordering::SeqCst));
    assert_eq!(host.latest_kv_puts.load(Ordering::SeqCst), 1);
}

struct BarrierTurnPrepHost {
    inner: FakeHost,
    ext_started: Arc<AtomicBool>,
    mcp_started: Arc<AtomicBool>,
}

impl Host for BarrierTurnPrepHost {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        if service == services::STORAGE && method == "kv_get" && input["namespace"] == "loop_status"
        {
            let flag = self.mcp_started.clone();
            return Box::pin(async move {
                WaitForFlag(flag).await;
                self.inner.call(service, method, input).await
            });
        }
        if service == services::STORAGE
            && method == "kv_get"
            && input["key"]
                .as_str()
                .is_some_and(|k| k.starts_with("ext_session:"))
        {
            self.ext_started.store(true, Ordering::SeqCst);
            let flag = self.mcp_started.clone();
            return Box::pin(async move {
                WaitForFlag(flag).await;
                self.inner.call(service, method, input).await
            });
        }
        if service == services::STORAGE
            && method == "kv_put"
            && input["namespace"] == MCP_TOKENS_NAMESPACE
        {
            self.mcp_started.store(true, Ordering::SeqCst);
        }
        self.inner.call(service, method, input)
    }

    fn emit<'a>(&'a self, topic: &'a str, data: Value) -> HostFuture<'a, Result<(), HostError>> {
        self.inner.emit(topic, data)
    }
}

#[test]
fn turn_prep_runs_detail_ext_session_and_mcp_binding_concurrently() {
    let inner = setup_configured_host();
    inner.kv.lock().unwrap().insert(
        ("loop_status".to_owned(), "sess-42".to_owned()),
        json!({"running": true}),
    );
    inner.kv.lock().unwrap().insert(
        (
            crate::manifest::NAMESPACE.to_owned(),
            "ext_session:sess-42".to_owned(),
        ),
        json!({"harness_id": "demo-cli", "external_session_id": "ext-prior"}),
    );
    let host = BarrierTurnPrepHost {
        inner,
        ext_started: Arc::new(AtomicBool::new(false)),
        mcp_started: Arc::new(AtomicBool::new(false)),
    };
    let mut turn = sample_turn();
    turn.fresh = false;
    let res: ExternalTurnRes = serde_json::from_value(
        block_on(api::dispatch(
            &host,
            services::ACP_REMOTE,
            "run_external_turn",
            encode(&turn).unwrap(),
        ))
        .unwrap(),
    )
    .unwrap();
    assert_eq!(res.answer, "Hello world");
    assert!(host.ext_started.load(Ordering::SeqCst));
    assert!(host.mcp_started.load(Ordering::SeqCst));
    let req = host.inner.last_proxy_req.lock().unwrap().clone().unwrap();
    assert_eq!(req.external_session_id.as_deref(), Some("ext-prior"));
    assert!(req.mcp.is_some());
    assert_eq!(
        host.inner.kv.lock().unwrap()[&("loop_status".to_owned(), "sess-42".to_owned())]["detail"],
        json!("Starting Demo CLI...")
    );
}

#[test]
fn pre_first_byte_stale_turn_recovers_with_force_refresh_once() {
    let ok_sse = HttpResponse {
        status: 200,
        headers: BTreeMap::new(),
        body: "data: {\"type\":\"done\",\"answer\":\"recovered ok\"}\n\n".to_owned(),
    };
    for first_err in [
        Ok(HttpResponse {
            status: 503,
            headers: BTreeMap::new(),
            body: "archived".to_owned(),
        }),
        Err(HostError::new("http", "connection refused")),
        Err(HostError::new(
            "http",
            "error sending request for url (https://stale.example.com/v1/turns/stream): tcp connect error: connection refused",
        )),
        Err(HostError::new(
            "http_timeout",
            "request timed out after 120s waiting for response headers: https://stale.example.com/v1/turns/stream",
        )),
    ] {
        let host = setup_ephemeral_host();
        *host.stream_queue.lock().unwrap() = vec![first_err, Ok(ok_sse.clone())];
        let res: ExternalTurnRes = serde_json::from_value(
            block_on(api::dispatch(
                &host,
                services::ACP_REMOTE,
                "run_external_turn",
                encode(&sample_turn()).unwrap(),
            ))
            .unwrap(),
        )
        .unwrap();
        assert_eq!(res.answer, "recovered ok");
        assert_eq!(*host.stream_calls.lock().unwrap(), 2);
        assert_eq!(*host.ensure_refresh_flags.lock().unwrap(), vec![false, true]);
        assert_eq!(mcp_token_count(&host), 0);
    }
}

fn setup_cloud_readonly_host() -> FakeHost {
    let host = FakeHost::default();
    block_on(crate::store::put(&host, "runtimes", "default", &"cloud")).unwrap();
    *host.pool_projection.lock().unwrap() = json!({
        "active_host_id":"remote","idle_timeout_secs":120,
        "hosts":[{"id":"remote","label":"Remote","service":"fixture","plugin_id":"test",
            "icon":"","description":"","readiness":"ready"}],
        "harnesses":[sample_harness()],
        "auth_statuses":[],
        "harness_integrations":[]
    });
    let _ = block_on(api::dispatch(&host, services::ACP_REMOTE, "list", Value::Null)).unwrap();
    host.pool_inputs.lock().unwrap().clear();
    host
}

#[test]
fn cloud_readonly_calls_skip_projection_and_patch_local_cache() {
    let host = setup_cloud_readonly_host();
    *host.pool_raw_response.lock().unwrap() = Some(json!({"items": []}));
    let batch = block_on(api::dispatch(
        &host,
        services::ACP_REMOTE,
        "list_models_batch",
        json!({"items": [], "force": false}),
    ))
    .unwrap();
    assert_eq!(batch, json!({"items": []}));

    let auth = AcpAuthStatus {
        harness_id: "demo-cli".to_owned(),
        host_id: "remote".to_owned(),
        state: AcpAuthState::SignedIn,
        identity: Some("cloud-user".to_owned()),
        detail: Some("Signed in".to_owned()),
        checked_at_ms: Some(123),
    };
    *host.pool_raw_response.lock().unwrap() = Some(encode(&auth).unwrap());
    let _ = block_on(api::dispatch(
        &host,
        services::ACP_REMOTE,
        "auth_status",
        json!({"harness_id": "demo-cli"}),
    ))
    .unwrap();

    let integ = AcpHarnessIntegrations {
        harness_id: "demo-cli".to_owned(),
        host_id: "remote".to_owned(),
        installed: true,
        integrations: Vec::new(),
        detail: Some("Installed".to_owned()),
        checked_at_ms: Some(124),
    };
    *host.pool_raw_response.lock().unwrap() = Some(encode(&integ).unwrap());
    let _ = block_on(api::dispatch(
        &host,
        services::ACP_REMOTE,
        "list_integrations",
        json!({"harness_id": "demo-cli"}),
    ))
    .unwrap();

    let inputs = host.pool_inputs.lock().unwrap().clone();
    assert_eq!(inputs.len(), 3);
    assert!(inputs.iter().all(|i| i["include_acp_projection"] == false));
    let cached = block_on(api::dispatch(
        &host,
        services::ACP_REMOTE,
        "list",
        json!({"cached_only": true}),
    ))
    .unwrap();
    assert_eq!(cached["auth_statuses"][0]["identity"], "cloud-user");
    assert_eq!(cached["harness_integrations"][0]["installed"], true);
}

#[test]
fn cloud_readonly_schedules_refresh_only_on_state_or_integration_change() {
    let host = setup_cloud_readonly_host();
    host.scheduled_timers.lock().unwrap().clear();
    let signed_in = AcpAuthStatus {
        harness_id: "demo-cli".to_owned(),
        host_id: "remote".to_owned(),
        state: AcpAuthState::SignedIn,
        identity: Some("cloud-user".to_owned()),
        detail: Some("Signed in".to_owned()),
        checked_at_ms: Some(100),
    };
    *host.pool_raw_response.lock().unwrap() = Some(encode(&signed_in).unwrap());
    let _ = block_on(api::dispatch(
        &host,
        services::ACP_REMOTE,
        "auth_status",
        json!({"harness_id": "demo-cli"}),
    ))
    .unwrap();
    assert_eq!(
        *host.scheduled_timers.lock().unwrap(),
        vec![crate::manifest::REFRESH_CLOUD_LIST_TOPIC.to_owned()]
    );

    host.scheduled_timers.lock().unwrap().clear();
    let mut steady = signed_in;
    steady.checked_at_ms = Some(200);
    *host.pool_raw_response.lock().unwrap() = Some(encode(&steady).unwrap());
    let _ = block_on(api::dispatch(
        &host,
        services::ACP_REMOTE,
        "auth_status",
        json!({"harness_id": "demo-cli"}),
    ))
    .unwrap();
    assert!(host.scheduled_timers.lock().unwrap().is_empty());

    let integ = AcpHarnessIntegrations {
        harness_id: "demo-cli".to_owned(),
        host_id: "remote".to_owned(),
        installed: true,
        integrations: Vec::new(),
        detail: Some("Installed".to_owned()),
        checked_at_ms: Some(201),
    };
    *host.pool_raw_response.lock().unwrap() = Some(encode(&integ).unwrap());
    let _ = block_on(api::dispatch(
        &host,
        services::ACP_REMOTE,
        "list_integrations",
        json!({"harness_id": "demo-cli"}),
    ))
    .unwrap();
    assert_eq!(
        *host.scheduled_timers.lock().unwrap(),
        vec![crate::manifest::REFRESH_CLOUD_LIST_TOPIC.to_owned()]
    );
}

type SeenEtags = Arc<std::sync::Mutex<Vec<(String, Option<String>)>>>;

struct EtagVersionsHost {
    inner: FakeHost,
    awake: Arc<AtomicBool>,
    ensure_calls: Arc<AtomicUsize>,
    probe_timeouts: Arc<std::sync::Mutex<Vec<Option<u64>>>>,
    sent_etags: SeenEtags,
}

impl Host for EtagVersionsHost {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        if method == "ensure_endpoint" {
            self.ensure_calls.fetch_add(1, Ordering::SeqCst);
            return self.inner.call(service, method, input);
        }
        if method == "peek_endpoint" {
            if !self.awake.load(Ordering::SeqCst) {
                return Box::pin(async { Ok(Value::Null) });
            }
            return Box::pin(async {
                Ok(json!({
                    "host_id": "custom",
                    "endpoint_url": "https://warm.example.com",
                    "headers": {},
                    "ephemeral": true
                }))
            });
        }
        if service == services::HTTP && method == "request" {
            let url = input["url"].as_str().unwrap_or_default().to_owned();
            if url.ends_with("/v1/versions/check") {
                self.probe_timeouts
                    .lock()
                    .unwrap()
                    .push(input["timeout_ms"].as_u64());
                return self.inner.call(service, method, input);
            }
            if url.contains("upstream.example.com") {
                let inm = input["headers"]["if-none-match"].as_str().map(str::to_owned);
                self.sent_etags.lock().unwrap().push((url.clone(), inm.clone()));
                if inm.as_deref() == Some("\"etag-v2\"") {
                    let resp = encode(&HttpResponse {
                        status: 304,
                        headers: BTreeMap::from([("etag".into(), "\"etag-v2\"".into())]),
                        body: String::new(),
                    });
                    return Box::pin(async move { resp });
                }
                let resp = encode(&HttpResponse {
                    status: 200,
                    headers: BTreeMap::from([("etag".into(), "\"etag-v2\"".into())]),
                    body: r#"{"version":"2.0.0"}"#.to_owned(),
                });
                return Box::pin(async move { resp });
            }
        }
        self.inner.call(service, method, input)
    }

    fn emit<'a>(&'a self, topic: &'a str, data: Value) -> HostFuture<'a, Result<(), HostError>> {
        self.inner.emit(topic, data)
    }
}

fn setup_batch_version_host(awake: bool) -> EtagVersionsHost {
    let inner = setup_ephemeral_host();
    let mut a = updatable_harness("cli-a", "CLI A");
    a.update.as_mut().unwrap().latest_source = Some(
        nacho_contracts::acp_remote::AcpLatestVersionSource::JsonHttp {
            url: "https://upstream.example.com/a".to_owned(),
            pointer: "/version".to_owned(),
        },
    );
    let mut b = updatable_harness("cli-b", "CLI B");
    b.update.as_mut().unwrap().latest_source = Some(
        nacho_contracts::acp_remote::AcpLatestVersionSource::JsonHttp {
            url: "https://upstream.example.com/b".to_owned(),
            pointer: "/version".to_owned(),
        },
    );
    register_harnesses(&inner, vec![a, b]);
    set_json_resp(
        &inner.versions_response,
        serde_json::to_string(&AcpProxyVersionsCheckRes {
            versions: vec![
                AcpProxyInstalledVersion {
                    harness_id: "cli-a".to_owned(),
                    installed: true,
                    version: Some("1.0.0".to_owned()),
                    detail: None,
                },
                AcpProxyInstalledVersion {
                    harness_id: "cli-b".to_owned(),
                    installed: true,
                    version: Some("2.0.0".to_owned()),
                    detail: None,
                },
            ],
        })
        .unwrap(),
    );
    EtagVersionsHost {
        inner,
        awake: Arc::new(AtomicBool::new(awake)),
        ensure_calls: Arc::new(AtomicUsize::new(0)),
        probe_timeouts: Arc::new(std::sync::Mutex::new(Vec::new())),
        sent_etags: Arc::new(std::sync::Mutex::new(Vec::new())),
    }
}

fn count_updates_events(host: &EtagVersionsHost) -> usize {
    host.inner
        .emitted
        .lock()
        .unwrap()
        .iter()
        .filter(|topic| topic.as_str() == nacho_contracts::topics::UPDATES_CHANGED)
        .count()
}

fn assert_batch_outcomes(res: &Value) {
    assert_eq!(res["ok"], true);
    assert_eq!(res["outcome"], "applied");
    assert_eq!(res["items"].as_array().unwrap().len(), 2);
    assert_eq!(res["items"][0]["outcome"], "applied");
    assert_eq!(res["items"][1]["outcome"], "up_to_date");
}

#[test]
fn managed_batch_check_never_wakes_asleep_vm_uses_etags_and_emits_once() {
    let host = setup_batch_version_host(true);
    host.inner.emitted.lock().unwrap().clear();
    let payload = json!({"id": "*", "ids": ["cli-a", "cli-b"]});
    let first = block_on(api::dispatch(
        &host,
        crate::manifest::UPDATE_SERVICE,
        "check",
        payload.clone(),
    ))
    .unwrap();
    assert_batch_outcomes(&first);
    assert_eq!(*host.probe_timeouts.lock().unwrap(), vec![Some(3_000)]);
    assert_eq!(count_updates_events(&host), 1);

    host.awake.store(false, Ordering::SeqCst);
    host.probe_timeouts.lock().unwrap().clear();
    host.inner.emitted.lock().unwrap().clear();
    let second = block_on(api::dispatch(
        &host,
        crate::manifest::UPDATE_SERVICE,
        "check",
        payload,
    ))
    .unwrap();
    assert_batch_outcomes(&second);
    assert_eq!(host.ensure_calls.load(Ordering::SeqCst), 0);
    assert!(host.probe_timeouts.lock().unwrap().is_empty());
    let etags = host.sent_etags.lock().unwrap().clone();
    assert_eq!(etags.len(), 4);
    assert!(etags[0].1.is_none() && etags[1].1.is_none());
    assert_eq!(etags[2].1.as_deref(), Some("\"etag-v2\""));
    assert_eq!(etags[3].1.as_deref(), Some("\"etag-v2\""));
    assert_eq!(count_updates_events(&host), 1);
}

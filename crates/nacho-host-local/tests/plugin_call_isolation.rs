#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::error::Error;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::http::StatusCode;
use nacho_contracts::services;
use nacho_contracts::ui::{RegisterUiProviderReq, UiNode, UiSnapshot, UiSurface, UiTone};
use nacho_host_local::{
    WasmtimeLoader, boot_full_kernel_with_policy, build_router, default_host_dispatch_policy,
};
use nacho_kernel::{
    BoxFuture, CallClass, Context, DispatchPolicy, Kernel, KernelError, Manifest, Payload,
    PluginInstance, PluginQueuePolicy,
};
use serde_json::json;
use tokio::net::TcpListener;
use tokio::sync::Notify;

struct SlowUiProvider;

impl PluginInstance for SlowUiProvider {
    fn describe(&self) -> Manifest {
        Manifest {
            id: "test.slow-ui".to_owned(),
            version: "0.1.0".to_owned(),
            provides: vec!["service.test.slow_ui".to_owned()],
            requires: vec![services::UI.to_owned()],
        }
    }

    fn mount<'a>(
        &'a self,
        ctx: Context,
        _config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            ctx.provide_service("service.test.slow_ui")?;
            let req = RegisterUiProviderReq {
                id: "slow-ui-root".to_owned(),
                plugin_id: "test.slow-ui".to_owned(),
                service: "service.test.slow_ui".to_owned(),
                priority: 200,
                scoped_invalidation: false,
            };
            ctx.call_service(services::UI, "register_provider", Payload::json(&req)?)
                .await?;
            Ok(())
        })
    }

    fn invoke_service<'a>(
        &'a self,
        _service: &'a str,
        method: &'a str,
        _input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        let method = method.to_owned();
        Box::pin(async move {
            if method == "render_ui" {
                std::future::pending::<()>().await;
            }
            Err(KernelError::plugin("unknown_method", method))
        })
    }
}

struct HealthyUiProvider;

impl PluginInstance for HealthyUiProvider {
    fn describe(&self) -> Manifest {
        Manifest {
            id: "test.healthy-ui".to_owned(),
            version: "0.1.0".to_owned(),
            provides: vec!["service.test.healthy_ui".to_owned()],
            requires: vec![services::UI.to_owned()],
        }
    }

    fn mount<'a>(
        &'a self,
        ctx: Context,
        _config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            ctx.provide_service("service.test.healthy_ui")?;
            let req = RegisterUiProviderReq {
                id: "healthy-ui-root".to_owned(),
                plugin_id: "test.healthy-ui".to_owned(),
                service: "service.test.healthy_ui".to_owned(),
                priority: 150,
                scoped_invalidation: false,
            };
            ctx.call_service(services::UI, "register_provider", Payload::json(&req)?)
                .await?;
            Ok(())
        })
    }

    fn invoke_service<'a>(
        &'a self,
        _service: &'a str,
        method: &'a str,
        _input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        let method = method.to_owned();
        Box::pin(async move {
            if method == "render_ui" {
                let surface = UiSurface {
                    id: "healthy-ui-root".to_owned(),
                    plugin_id: "test.healthy-ui".to_owned(),
                    service: "service.test.healthy_ui".to_owned(),
                    priority: 150,
                    root: UiNode::Text {
                        value: "healthy-fallback".to_owned(),
                        tone: UiTone::Default,
                        bold: false,
                    },
                };
                return Payload::json(&surface);
            }
            Err(KernelError::plugin("unknown_method", method))
        })
    }
}

struct HealthyService;

impl PluginInstance for HealthyService {
    fn describe(&self) -> Manifest {
        Manifest {
            id: "test.healthy-svc".to_owned(),
            version: "0.1.0".to_owned(),
            provides: vec!["service.healthy".to_owned()],
            requires: Vec::new(),
        }
    }

    fn mount<'a>(
        &'a self,
        ctx: Context,
        _config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            ctx.provide_service("service.healthy")?;
            Ok(())
        })
    }

    fn invoke_service<'a>(
        &'a self,
        _service: &'a str,
        _method: &'a str,
        _input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move { Payload::json(&"alive") })
    }
}

struct GatePlugin {
    gate: Arc<Notify>,
}

impl PluginInstance for GatePlugin {
    fn describe(&self) -> Manifest {
        Manifest {
            id: "test.gate".to_owned(),
            version: "0.1.0".to_owned(),
            provides: vec!["service.gate".to_owned()],
            requires: Vec::new(),
        }
    }

    fn max_concurrency(&self) -> Option<usize> {
        Some(1)
    }

    fn mount<'a>(
        &'a self,
        ctx: Context,
        _config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            ctx.provide_service("service.gate")?;
            Ok(())
        })
    }

    fn invoke_service<'a>(
        &'a self,
        _service: &'a str,
        method: &'a str,
        _input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        let gate = Arc::clone(&self.gate);
        let method = method.to_owned();
        Box::pin(async move {
            if method == "hang" {
                std::future::pending::<()>().await;
            }
            gate.notified().await;
            Payload::json(&"ok")
        })
    }
}

#[test]
fn host_default_policy_classifies_streams_and_ui_renders() {
    let policy = default_host_dispatch_policy();
    assert_eq!(
        policy.resolve_class(services::HTTP, "request_stream"),
        CallClass::Stream
    );
    assert_eq!(policy.resolve_timeout(services::HTTP, "request_stream"), None);
    assert_eq!(policy.resolve_timeout(services::LOOP, "run_turn"), None);
    assert_eq!(policy.resolve_timeout("service.runtime.custom", "run_turn"), None);
    assert_eq!(policy.resolve_timeout("service.runtime.custom", "resume"), None);
    assert_eq!(policy.resolve_timeout("service.agent.custom", "run_external_turn"), None);
    assert_eq!(policy.resolve_timeout(services::RPC, "handle"), None);
    assert_eq!(
        policy.resolve_class(services::PROVIDERS, "refresh_models"),
        CallClass::LongRunning
    );
    assert_eq!(
        policy.resolve_class(services::PROVIDERS, "sync_stale_models"),
        CallClass::LongRunning
    );

    let render_timeout = policy
        .resolve_timeout("service.custom_widget", "render_ui")
        .expect("render_ui timeout");
    let snapshot_timeout = policy
        .resolve_timeout(services::UI, "get_snapshot")
        .expect("snapshot timeout");
    assert!(render_timeout < snapshot_timeout);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stalled_ui_provider_does_not_block_ui_snapshot() -> Result<(), Box<dyn Error>> {
    let policy = default_host_dispatch_policy()
        .with_class_timeout(CallClass::Interactive, Some(Duration::from_millis(80)));
    let (kernel, _rpc) = boot_full_kernel_with_policy(None, true, policy).await?;
    kernel
        .register_plugin(Arc::new(HealthyUiProvider), Payload::empty())
        .await?;
    kernel
        .register_plugin(Arc::new(SlowUiProvider), Payload::empty())
        .await?;

    let started = Instant::now();
    let req = Payload::json(&json!({ "include_surfaces": false }))?;
    let res = kernel
        .call_service(services::UI, "get_snapshot", req)
        .await?;
    assert!(started.elapsed() < Duration::from_secs(2));

    let snapshot: UiSnapshot = res.parse_json()?;
    match snapshot.root {
        Some(UiNode::Text { value, .. }) => assert_eq!(value, "healthy-fallback"),
        other => return Err(format!("expected healthy fallback root, got {other:?}").into()),
    }
    Ok(())
}

async fn assert_healthy_pings(kernel: &Kernel, count: usize) -> Result<(), Box<dyn Error>> {
    let started = Instant::now();
    for _ in 0..count {
        let alive: String = kernel
            .call_service("service.healthy", "ping", Payload::empty())
            .await?
            .parse_json()?;
        assert_eq!(alive, "alive");
    }
    assert!(started.elapsed() < Duration::from_millis(500));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spinning_wasm_plugin_times_out_without_starving_healthy_plugin()
-> Result<(), Box<dyn Error>> {
    let wasm = common::build_wasm_plugin(
        "crates/nacho-host-local/tests/fixtures/spin-service",
        "nacho_test_spin_service",
        "spin-service",
    )?;
    let policy = DispatchPolicy::default()
        .with_class_timeout(CallClass::Standard, Some(Duration::from_millis(120)));
    let loader = Arc::new(WasmtimeLoader::new(tokio::runtime::Handle::current())?);
    let kernel = Kernel::with_loader_and_policy(loader, policy);
    let plugin_id = kernel.load_bytes(&wasm, Payload::empty()).await?;
    kernel
        .register_plugin(Arc::new(HealthyService), Payload::empty())
        .await?;

    let pong: String = kernel
        .call_service("fixture.spin", "ping", Payload::empty())
        .await?
        .parse_json()?;
    assert_eq!(pong, "pong");

    let k_spin = kernel.clone();
    let spin_task = tokio::spawn(async move {
        k_spin
            .call_service("fixture.spin", "spin", Payload::empty())
            .await
    });
    assert_healthy_pings(&kernel, 5).await?;

    let spin_err = spin_task.await?.unwrap_err();
    assert!(matches!(spin_err, KernelError::CallTimeout { .. }));

    let poisoned_err = kernel
        .call_service("fixture.spin", "ping", Payload::empty())
        .await
        .unwrap_err();
    assert!(
        matches!(poisoned_err, KernelError::Plugin { ref code, .. } if code == "wasm_interrupted")
    );

    kernel.reload_bytes(&plugin_id, &wasm, None).await?;
    let recovered: String = kernel
        .call_service("fixture.spin", "ping", Payload::empty())
        .await?
        .parse_json()?;
    assert_eq!(recovered, "pong");
    Ok(())
}

async fn spawn_router(router: axum::Router) -> Result<(SocketAddr, tokio::task::JoinHandle<()>), Box<dyn Error>> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    Ok((addr, server))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_http_maps_timeout_and_overloaded_status_codes() -> Result<(), Box<dyn Error>> {
    let policy = default_host_dispatch_policy()
        .with_method_timeout("service.gate", "hang", Some(Duration::from_millis(50)))
        .with_method_class("service.gate", "hold", CallClass::Stream)
        .with_plugin_queue(
            "test.gate",
            PluginQueuePolicy {
                max_in_flight: 1,
                max_queued: 0,
            },
        );
    let (kernel, rpc) = boot_full_kernel_with_policy(None, true, policy).await?;
    let gate = Arc::new(Notify::new());
    kernel
        .register_plugin(
            Arc::new(GatePlugin {
                gate: Arc::clone(&gate),
            }),
            Payload::empty(),
        )
        .await?;
    let (addr, server) = spawn_router(build_router(kernel.clone(), rpc)).await?;
    let client = reqwest::Client::new();

    let timeout_res = client
        .post(format!("http://{addr}/sessions/s1/service/service.gate/hang"))
        .send()
        .await?;
    assert_eq!(timeout_res.status(), StatusCode::GATEWAY_TIMEOUT);

    let hold_kernel = kernel.clone();
    let hold_task = tokio::spawn(async move {
        hold_kernel
            .call_service("service.gate", "hold", Payload::empty())
            .await
    });
    tokio::time::sleep(Duration::from_millis(25)).await;

    let overloaded_res = client
        .post(format!("http://{addr}/sessions/s1/service/service.gate/hold"))
        .send()
        .await?;
    assert_eq!(overloaded_res.status(), StatusCode::SERVICE_UNAVAILABLE);

    gate.notify_one();
    assert!(hold_task.await?.is_ok());
    server.abort();
    Ok(())
}

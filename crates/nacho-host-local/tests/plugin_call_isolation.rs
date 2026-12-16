#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::error::Error;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::http::StatusCode;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use nacho_contracts::protocol::PluginLoadReq;
use nacho_contracts::services;
use nacho_contracts::timer::CancelOwnerTimersReq;
use nacho_contracts::ui::{RegisterUiProviderReq, UiNode, UiSnapshot, UiSurface, UiTone};
use nacho_host_local::{
    KernelControlPlugin, SqliteStoragePlugin, WasmtimeLoader, boot_full_kernel_with_policy,
    build_router, default_host_dispatch_policy,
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
    kernel.load_bytes(&wasm, Payload::empty()).await?;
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

    let auto_recovered: String = kernel
        .call_service("fixture.spin", "ping", Payload::empty())
        .await?
        .parse_json()?;
    assert_eq!(auto_recovered, "pong");

    let via_ctx: String = kernel
        .call_service("fixture.spin", "call_healthy", Payload::empty())
        .await?
        .parse_json()?;
    assert_eq!(via_ctx, "alive");

    kernel
        .register_plugin(
            Arc::new(ReentryPeer {
                ctx: std::sync::Mutex::new(None),
            }),
            Payload::empty(),
        )
        .await?;
    let bounced: String = kernel
        .call_service("fixture.spin", "ping_reentrant", Payload::empty())
        .await?
        .parse_json()?;
    assert_eq!(bounced, "pong");

    let instance = kernel.load_instance_bytes(&wasm)?;
    kernel
        .replace_batch(vec![instance], Arc::new(()), async { Ok(()) }, || Ok(()))
        .await?;
    let reloaded: String = kernel
        .call_service("fixture.spin", "ping", Payload::empty())
        .await?
        .parse_json()?;
    assert_eq!(reloaded, "pong");
    Ok(())
}

struct ReentryPeer {
    ctx: std::sync::Mutex<Option<Context>>,
}

impl PluginInstance for ReentryPeer {
    fn describe(&self) -> Manifest {
        Manifest {
            id: "test.reentry-peer".to_owned(),
            version: "0.1.0".to_owned(),
            provides: vec!["service.reentry_peer".to_owned()],
            requires: vec!["fixture.spin".to_owned()],
        }
    }

    fn mount<'a>(
        &'a self,
        ctx: Context,
        _config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            ctx.provide_service("service.reentry_peer")?;
            *self.ctx.lock().unwrap() = Some(ctx);
            Ok(())
        })
    }

    fn invoke_service<'a>(
        &'a self,
        _service: &'a str,
        _method: &'a str,
        _input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move {
            let ctx = self.ctx.lock().unwrap().clone().unwrap();
            ctx.call_service("fixture.spin", "ping", Payload::empty())
                .await
        })
    }
}

struct ReentrantReloadCaller {
    ctx: std::sync::Mutex<Option<Context>>,
}

impl PluginInstance for ReentrantReloadCaller {
    fn describe(&self) -> Manifest {
        Manifest {
            id: "test.reentrant-caller".to_owned(),
            version: "0.1.0".to_owned(),
            provides: vec!["service.test.reentrant".to_owned()],
            requires: vec![services::KERNEL_CONTROL.to_owned()],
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
            ctx.provide_service("service.test.reentrant")?;
            *self.ctx.lock().unwrap() = Some(ctx);
            Ok(())
        })
    }

    fn invoke_service<'a>(
        &'a self,
        _service: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        let method = method.to_owned();
        Box::pin(async move {
            if method == "trigger_load" {
                let ctx = self.ctx.lock().unwrap().clone().unwrap();
                return ctx
                    .call_service(services::KERNEL_CONTROL, "load_plugin", input)
                    .await;
            }
            if method == "ping" {
                return Payload::json(&"ok");
            }
            Err(KernelError::plugin("unknown_method", method))
        })
    }
}

struct SelfReloadLoader {
    target_requires: Vec<String>,
    version: std::sync::atomic::AtomicU32,
}

impl nacho_kernel::PluginLoader for SelfReloadLoader {
    fn load(&self, _bytes: &[u8]) -> Result<Arc<dyn PluginInstance>, KernelError> {
        let v = self
            .version
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1;
        Ok(Arc::new(DependentReloadTarget {
            version: format!("0.{v}.0"),
            requires: self.target_requires.clone(),
        }))
    }
}

struct DependentReloadTarget {
    version: String,
    requires: Vec<String>,
}

impl PluginInstance for DependentReloadTarget {
    fn describe(&self) -> Manifest {
        Manifest {
            id: "test.dependent-target".to_owned(),
            version: self.version.clone(),
            provides: vec!["service.test.dependent".to_owned()],
            requires: self.requires.clone(),
        }
    }

    fn mount<'a>(
        &'a self,
        ctx: Context,
        _config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            ctx.provide_service("service.test.dependent")?;
            let _ = ctx
                .call_service("service.test.reentrant", "ping", Payload::empty())
                .await?;
            Ok(())
        })
    }

    fn invoke_service<'a>(
        &'a self,
        _service: &'a str,
        _method: &'a str,
        _input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        let version = self.version.clone();
        Box::pin(async move { Payload::json(&version) })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reentrant_load_plugin_commits_without_deadlocking() -> Result<(), Box<dyn Error>> {
    let loader = Arc::new(SelfReloadLoader {
        target_requires: vec!["service.test.reentrant".to_owned()],
        version: std::sync::atomic::AtomicU32::new(0),
    });
    let policy = DispatchPolicy::default()
        .with_class_timeout(CallClass::Standard, Some(Duration::from_secs(2)));
    let kernel = Kernel::with_loader_and_policy(loader, policy);
    kernel
        .register_plugin(Arc::new(SqliteStoragePlugin::in_memory()?), Payload::empty())
        .await?;
    kernel
        .register_plugin(
            Arc::new(KernelControlPlugin::new(kernel.clone())),
            Payload::empty(),
        )
        .await?;
    kernel
        .register_plugin(
            Arc::new(ReentrantReloadCaller {
                ctx: std::sync::Mutex::new(None),
            }),
            Payload::empty(),
        )
        .await?;
    kernel.load_bytes(b"v1", Payload::empty()).await?;

    let started = Instant::now();
    let req = PluginLoadReq {
        wasm_base64: STANDARD.encode(b"v2"),
    };
    let res: serde_json::Value = kernel
        .call_service("service.test.reentrant", "trigger_load", Payload::json(&req)?)
        .await?
        .parse_json()?;
    assert!(started.elapsed() < Duration::from_secs(1));
    assert_eq!(res["reloaded"], true);
    assert_eq!(res["plugin_id"], "test.dependent-target");

    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match kernel
            .call_service("service.test.dependent", "version", Payload::empty())
            .await
        {
            Ok(payload) => {
                let ver: String = payload.parse_json()?;
                if ver == "0.2.0" {
                    break;
                }
            }
            Err(KernelError::ServiceNotFound(_)) => {}
            Err(err) => return Err(err.into()),
        }
        assert!(Instant::now() < deadline, "deferred reload did not complete");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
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

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn wasm_interactive_calls_survive_background_contention_and_traps()
-> Result<(), Box<dyn Error>> {
    let wasm = common::build_wasm_plugin(
        "crates/nacho-host-local/tests/fixtures/spin-service",
        "nacho_test_spin_service",
        "spin-service",
    )?;
    let loader = Arc::new(WasmtimeLoader::new(tokio::runtime::Handle::current())?);
    let kernel = Kernel::with_loader_and_policy(loader, default_host_dispatch_policy());
    kernel.load_bytes(&wasm, Payload::empty()).await?;
    for event in [true, false] {
        let background = kernel.clone();
        let task = tokio::spawn(async move {
            if event {
                background.emit("fixture.busy", Payload::empty()).await
            } else {
                background
                    .call_service("fixture.spin", "spin", Payload::empty())
                    .await
            }
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        let render = kernel.call_service("fixture.spin", "render_ui", Payload::empty());
        let response = tokio::time::timeout(Duration::from_secs(1), render).await??;
        assert_eq!(response.parse_json::<String>()?, "pong");
        if event {
            tokio::time::timeout(Duration::from_secs(1), task).await???;
        } else {
            assert!(!task.is_finished());
            task.abort();
            let _ = task.await;
        }
    }
    assert!(
        kernel
            .call_service("fixture.spin", "trap", Payload::empty())
            .await
            .is_err()
    );
    let response = kernel
        .call_service("fixture.spin", "ping", Payload::empty())
        .await?;
    assert_eq!(response.parse_json::<String>()?, "pong");
    Ok(())
}

struct SlotProbe {
    id: &'static str,
    renders: std::sync::atomic::AtomicUsize,
}

impl PluginInstance for SlotProbe {
    fn describe(&self) -> Manifest {
        Manifest {
            id: self.id.into(),
            version: "1".into(),
            provides: vec![self.id.into()],
            requires: vec!["service.ui.shell".into()],
        }
    }

    fn mount<'a>(&'a self, ctx: Context, _: Payload) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            ctx.provide_service(self.id)?;
            let req = json!({
                "id": self.id, "plugin_id": self.id, "service": self.id, "slot": "test"
            });
            ctx.call_service(
                "service.ui.shell",
                "register_slot_provider",
                Payload::json(&req)?,
            )
            .await?;
            Ok(())
        })
    }

    fn invoke_service<'a>(
        &'a self,
        _: &'a str,
        method: &'a str,
        _: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move {
            assert_eq!(method, "render_ui");
            let n = self
                .renders
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            match (self.id, n) {
                ("test.slow", 1) => std::future::pending().await,
                ("test.slow", 2) => Err(KernelError::plugin("broken", "failed render")),
                _ => Payload::json(&json!({
                    "id": self.id, "plugin_id": self.id, "service": self.id, "priority": 1,
                    "root": {"type":"text", "value":format!("{}-{n}", self.id)}
                })),
            }
        })
    }
}

async fn cancel_background_timers(kernel: &Kernel) -> Result<(), Box<dyn Error>> {
    for owner in ["nacho.app-updater", "nacho.acp-remote", "nacho.github"] {
        let request = Payload::json(&CancelOwnerTimersReq {
            owner_plugin_id: owner.to_owned(),
        })?;
        let _ = kernel
            .call_service(services::TIMER, "cancel_owner", request)
            .await;
    }
    kernel.drain_events().await;
    Ok(())
}

#[tokio::test]
async fn stalled_slot_preserves_only_its_own_last_good_surface() -> Result<(), Box<dyn Error>> {
    let (kernel, _rpc) =
        boot_full_kernel_with_policy(None, true, default_host_dispatch_policy()).await?;
    cancel_background_timers(&kernel).await?;
    for id in ["test.slow", "test.fast"] {
        let probe = SlotProbe {
            id,
            renders: Default::default(),
        };
        kernel
            .register_plugin(Arc::new(probe), Payload::empty())
            .await?;
    }
    for (fast, slow) in [0, 0, 0, 3].into_iter().enumerate() {
        kernel
            .emit(
                nacho_contracts::topics::UI_SLOT_UPDATED,
                Payload::json(&json!({"slot_id":"test"}))?,
            )
            .await?;
        kernel.drain_events().await;
        let start = Instant::now();
        let req = Payload::json(&json!({"slot":"test"}))?;
        let call = kernel.call_service("service.ui.shell", "render_slot", req);
        let response = tokio::time::timeout(Duration::from_secs(12), call).await??;
        if fast == 1 {
            assert!(start.elapsed() >= Duration::from_secs(4));
        }
        let rendered = response.parse_json::<serde_json::Value>()?;
        let nodes = rendered["nodes"].as_array().ok_or("missing nodes")?;
        assert_eq!(
            nodes.len(),
            2,
            "fast={fast} slow={slow} elapsed={:?} nodes={nodes:?}",
            start.elapsed()
        );
        assert_eq!(nodes[0]["value"], format!("test.fast-{fast}"));
        assert_eq!(nodes[1]["value"], format!("test.slow-{slow}"));
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn parallel_render_deadline_does_not_shorten_non_render_calls() -> Result<(), Box<dyn Error>>
{
    let kernel = Kernel::new();
    let gate = Arc::new(Notify::new());
    kernel
        .register_plugin(
            Arc::new(GatePlugin { gate: gate.clone() }),
            Payload::empty(),
        )
        .await?;
    kernel
        .register_plugin(
            Arc::new(KernelControlPlugin::new(kernel.clone())),
            Payload::empty(),
        )
        .await?;
    let calls = Payload::json(&json!([
        {"service":"service.gate","method":"render_ui","input":null},
        {"service":"service.gate","method":"other","input":null}
    ]))?;
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(6)).await;
        gate.notify_one();
    });
    let response = kernel
        .call_service(services::KERNEL_CONTROL, "call_parallel", calls)
        .await?;
    let results: Vec<Result<String, String>> = response.parse_json()?;
    assert!(
        results[0]
            .as_ref()
            .is_err_and(|err| err.contains("timed out"))
    );
    assert_eq!(results[1].as_deref(), Ok("ok"));
    Ok(())
}

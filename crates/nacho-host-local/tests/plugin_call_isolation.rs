#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::error::Error;
use std::sync::Arc;
use std::time::{Duration, Instant};

use nacho_contracts::services;
use nacho_contracts::timer::CancelOwnerTimersReq;
use nacho_host_local::{
    WasmtimeLoader, boot_full_kernel_with_policy, default_host_dispatch_policy,
};
use nacho_kernel::{
    BoxFuture, CallClass, Context, DispatchPolicy, Kernel, KernelError, Manifest, Payload,
    PluginInstance,
};
use serde_json::json;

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
    let wasm = common::build_wasm("crates/nacho-host-local/tests/fixtures/spin-service")?;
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
    tokio::time::pause();
    for (fast, slow) in [0, 0, 0, 3].into_iter().enumerate() {
        kernel
            .emit(
                nacho_contracts::topics::UI_SLOT_UPDATED,
                Payload::json(&json!({"slot_id":"test"}))?,
            )
            .await?;
        kernel.drain_events().await;
        let start = tokio::time::Instant::now();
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

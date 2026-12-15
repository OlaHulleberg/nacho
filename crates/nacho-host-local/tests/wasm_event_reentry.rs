#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::error::Error;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nacho_host_local::WasmtimeLoader;
use nacho_kernel::{
    BoxFuture, CallClass, Context, DispatchPolicy, Kernel, KernelError, Manifest, Payload,
    PluginInstance,
};
use tokio::sync::Notify;
use tokio::time::timeout;

const LIMIT: Duration = Duration::from_secs(10);

struct EmitterService {
    ctx: Mutex<Option<Context>>,
}

impl EmitterService {
    fn new() -> Self {
        Self {
            ctx: Mutex::new(None),
        }
    }
}

impl PluginInstance for EmitterService {
    fn describe(&self) -> Manifest {
        Manifest {
            id: "test.emitter".to_owned(),
            version: "0.1.0".to_owned(),
            provides: vec!["service.emitter".to_owned()],
            requires: Vec::new(),
        }
    }

    fn mount<'a>(
        &'a self,
        ctx: Context,
        _config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            ctx.provide_service("service.emitter")?;
            *self.ctx.lock().unwrap() = Some(ctx);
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
            if method != "emit_ping" {
                return Err(KernelError::plugin("unknown_method", method));
            }
            let ctx = self.ctx.lock().unwrap().clone().unwrap();
            ctx.emit("fixture.ping", Payload::empty()).await?;
            Payload::json(&"emitted")
        })
    }
}

struct RelayService {
    ctx: Mutex<Option<Context>>,
}

impl RelayService {
    fn new() -> Self {
        Self {
            ctx: Mutex::new(None),
        }
    }
}

impl PluginInstance for RelayService {
    fn describe(&self) -> Manifest {
        Manifest {
            id: "test.relay".to_owned(),
            version: "0.1.0".to_owned(),
            provides: vec!["service.relay".to_owned()],
            requires: vec!["service.emitter".to_owned()],
        }
    }

    fn mount<'a>(
        &'a self,
        ctx: Context,
        _config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            ctx.provide_service("service.relay")?;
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
            let ctx = self.ctx.lock().unwrap().clone().unwrap();
            ctx.call_service("service.emitter", &method, input).await
        })
    }
}

async fn received(kernel: &Kernel) -> Result<u32, Box<dyn Error>> {
    loop {
        let res = kernel
            .call_service("fixture.events", "count", Payload::empty())
            .await?;
        let count: u32 = res.parse_json()?;
        if count > 0 {
            return Ok(count);
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn wasm_plugin_that_emits_to_itself_while_mounting_does_not_deadlock()
-> Result<(), Box<dyn Error>> {
    let wasm = common::build_wasm_plugin(
        "crates/nacho-host-local/tests/fixtures/emit-on-mount",
        "nacho_test_emit_on_mount",
        "emit-on-mount",
    )?;
    let loader = Arc::new(WasmtimeLoader::new(tokio::runtime::Handle::current())?);
    let kernel = Kernel::with_loader(loader);

    let id = timeout(LIMIT, kernel.load_bytes(&wasm, Payload::empty()))
        .await
        .map_err(|_| "mount deadlocked: the plugin's own event waited on its own call")??;
    assert_eq!(id, "test.emit-on-mount");

    let count = timeout(LIMIT, received(&kernel))
        .await
        .map_err(|_| "the event emitted during mount was never delivered")??;
    assert_eq!(count, 1);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wasm_plugin_calling_service_that_emits_subscribed_topic_does_not_deadlock()
-> Result<(), Box<dyn Error>> {
    let wasm = common::build_wasm_plugin(
        "crates/nacho-host-local/tests/fixtures/emit-on-mount",
        "nacho_test_emit_on_mount",
        "emit-on-mount",
    )?;
    let policy = DispatchPolicy::default()
        .with_class_timeout(CallClass::Standard, Some(Duration::from_millis(300)));
    let loader = Arc::new(WasmtimeLoader::new(tokio::runtime::Handle::current())?);
    let kernel = Kernel::with_loader_and_policy(loader, policy);

    kernel
        .register_plugin(Arc::new(EmitterService::new()), Payload::empty())
        .await?;
    kernel
        .register_plugin(Arc::new(RelayService::new()), Payload::empty())
        .await?;
    let id = kernel.load_bytes(&wasm, Payload::empty()).await?;
    assert_eq!(id, "test.emit-on-mount");

    let initial: u32 = kernel
        .call_service("fixture.events", "count", Payload::empty())
        .await?
        .parse_json()?;
    assert_eq!(initial, 1);

    let direct: String = kernel
        .call_service("fixture.events", "forward", Payload::json(&"service.emitter")?)
        .await?
        .parse_json()?;
    assert_eq!(direct, "emitted");

    let after_direct: u32 = kernel
        .call_service("fixture.events", "count", Payload::empty())
        .await?
        .parse_json()?;
    assert_eq!(after_direct, 2);

    let relayed: String = kernel
        .call_service("fixture.events", "forward", Payload::json(&"service.relay")?)
        .await?
        .parse_json()?;
    assert_eq!(relayed, "emitted");

    let after_relay: u32 = kernel
        .call_service("fixture.events", "count", Payload::empty())
        .await?
        .parse_json()?;
    assert_eq!(after_relay, 3);
    Ok(())
}

struct GateService {
    entered: Arc<Notify>,
    release: Arc<Notify>,
}

impl PluginInstance for GateService {
    fn describe(&self) -> Manifest {
        Manifest {
            id: "test.gate".to_owned(),
            version: "0.1.0".to_owned(),
            provides: vec!["service.gate".to_owned()],
            requires: Vec::new(),
        }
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
        _method: &'a str,
        _input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        let entered = Arc::clone(&self.entered);
        let release = Arc::clone(&self.release);
        Box::pin(async move {
            entered.notify_one();
            release.notified().await;
            Payload::json(&"released")
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn event_emitted_from_another_task_while_wasm_plugin_is_busy_queues_without_blocking()
-> Result<(), Box<dyn Error>> {
    let wasm = common::build_wasm_plugin(
        "crates/nacho-host-local/tests/fixtures/emit-on-mount",
        "nacho_test_emit_on_mount",
        "emit-on-mount",
    )?;
    let loader = Arc::new(WasmtimeLoader::new(tokio::runtime::Handle::current())?);
    let kernel = Arc::new(Kernel::with_loader(loader));
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());

    kernel
        .register_plugin(
            Arc::new(GateService {
                entered: Arc::clone(&entered),
                release: Arc::clone(&release),
            }),
            Payload::empty(),
        )
        .await?;
    kernel.load_bytes(&wasm, Payload::empty()).await?;

    let busy_kernel = Arc::clone(&kernel);
    let busy_call = tokio::spawn(async move {
        busy_kernel
            .call_service("fixture.events", "forward", Payload::json(&"service.gate").unwrap())
            .await
    });
    timeout(LIMIT, entered.notified()).await?;

    timeout(
        Duration::from_secs(1),
        kernel.emit("fixture.ping", Payload::empty()),
    )
    .await
    .map_err(|_| "emit blocked waiting for busy WASM subscriber")??;

    release.notify_one();
    let res: String = timeout(LIMIT, busy_call).await???.parse_json()?;
    assert_eq!(res, "released");

    let count: u32 = kernel
        .call_service("fixture.events", "count", Payload::empty())
        .await?
        .parse_json()?;
    assert_eq!(count, 2);
    Ok(())
}

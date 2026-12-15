#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::error::Error;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nacho_host_local::{SqliteStoragePlugin, WasmtimeLoader};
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
    kernel.drain_events().await;
    Ok(kernel
        .call_service("fixture.events", "count", Payload::empty())
        .await?
        .parse_json()?)
}

async fn storage(kernel: &Kernel) -> Result<(), Box<dyn Error>> {
    kernel
        .register_plugin(
            Arc::new(SqliteStoragePlugin::in_memory()?),
            Payload::empty(),
        )
        .await?;
    Ok(())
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
    storage(&kernel).await?;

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
    storage(&kernel).await?;

    kernel
        .register_plugin(Arc::new(EmitterService::new()), Payload::empty())
        .await?;
    kernel
        .register_plugin(Arc::new(RelayService::new()), Payload::empty())
        .await?;
    let id = kernel.load_bytes(&wasm, Payload::empty()).await?;
    assert_eq!(id, "test.emit-on-mount");

    let initial = received(&kernel).await?;
    assert_eq!(initial, 1);

    let direct: String = kernel
        .call_service(
            "fixture.events",
            "forward",
            Payload::json(&"service.emitter")?,
        )
        .await?
        .parse_json()?;
    assert_eq!(direct, "emitted");

    let after_direct = received(&kernel).await?;
    assert_eq!(after_direct, 2);

    let relayed: String = kernel
        .call_service(
            "fixture.events",
            "forward",
            Payload::json(&"service.relay")?,
        )
        .await?
        .parse_json()?;
    assert_eq!(relayed, "emitted");

    let after_relay = received(&kernel).await?;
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
    storage(&kernel).await?;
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

    assert_eq!(received(&kernel).await?, 1);
    let busy_kernel = Arc::clone(&kernel);
    let busy_call = tokio::spawn(async move {
        busy_kernel
            .call_service(
                "fixture.events",
                "forward",
                Payload::json(&"service.gate").unwrap(),
            )
            .await
    });
    timeout(LIMIT, entered.notified()).await?;

    timeout(
        Duration::from_secs(1),
        kernel.emit("fixture.ping", Payload::empty()),
    )
    .await
    .map_err(|_| "emit blocked waiting for busy WASM subscriber")??;

    assert_eq!(timeout(LIMIT, received(&kernel)).await??, 2);
    release.notify_one();
    let res: String = timeout(LIMIT, busy_call).await???.parse_json()?;
    assert_eq!(res, "released");

    let count = received(&kernel).await?;
    assert_eq!(count, 2);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pooled_self_emit_survives_nested_and_independent_wasm_roots() -> Result<(), Box<dyn Error>>
{
    let loader = Arc::new(WasmtimeLoader::new(tokio::runtime::Handle::current())?);
    let kernel = Kernel::with_loader(loader);
    storage(&kernel).await?;
    for (path, name) in [
        ("emit-on-mount", "nacho_test_emit_on_mount"),
        ("caller-identity", "nacho_test_caller_identity"),
    ] {
        let bytes = common::build_wasm_plugin(
            &format!("crates/nacho-host-local/tests/fixtures/{path}"),
            name,
            path,
        )?;
        kernel.load_bytes(&bytes, Payload::empty()).await?;
    }
    assert_eq!(received(&kernel).await?, 1);
    let request = |service: &str, method: &str| {
        Payload::json(&serde_json::json!({"service":service,"method":method,"input":null}))
    };
    let emit = request("fixture.events", "emit_ping")?;
    let nested = kernel.call_service("fixture.events", "bounce", emit.clone());
    timeout(LIMIT, nested).await??;
    assert_eq!(timeout(LIMIT, received(&kernel)).await??, 2);

    let gate = Arc::new(GateService {
        entered: Arc::new(Notify::new()),
        release: Arc::new(Notify::new()),
    });
    kernel
        .register_plugin(gate.clone(), Payload::empty())
        .await?;
    let other = kernel.clone();
    let wait = request("service.gate", "wait")?;
    let blocked =
        tokio::spawn(async move { other.call_service("fixture.events", "bounce", wait).await });
    timeout(LIMIT, gate.entered.notified()).await?;
    let reverse = kernel.call_service("fixture.open", "forward", emit);
    timeout(LIMIT, reverse).await??;
    assert_eq!(timeout(LIMIT, received(&kernel)).await??, 3);
    assert!(!blocked.is_finished());
    gate.release.notify_one();
    assert_eq!(
        timeout(LIMIT, blocked).await???.parse_json::<String>()?,
        "released"
    );
    Ok(())
}

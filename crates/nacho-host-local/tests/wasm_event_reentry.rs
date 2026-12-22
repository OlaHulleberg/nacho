#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::error::Error;
use std::sync::Arc;
use std::time::Duration;

use nacho_host_local::{SqliteStoragePlugin, WasmtimeLoader};
use nacho_kernel::{BoxFuture, Context, Kernel, KernelError, Manifest, Payload, PluginInstance};
use tokio::sync::Notify;
use tokio::time::timeout;

const LIMIT: Duration = Duration::from_secs(10);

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
async fn pooled_self_emit_survives_nested_and_independent_wasm_roots() -> Result<(), Box<dyn Error>>
{
    let loader = Arc::new(WasmtimeLoader::new(tokio::runtime::Handle::current())?);
    let kernel = Kernel::with_loader(loader);
    storage(&kernel).await?;
    for path in ["emit-on-mount", "caller-identity"] {
        let bytes = common::build_wasm(&format!("crates/nacho-host-local/tests/fixtures/{path}"))?;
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

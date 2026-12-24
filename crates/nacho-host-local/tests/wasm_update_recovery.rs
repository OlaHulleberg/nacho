mod common;

use std::error::Error;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use nacho_contracts::services;
use nacho_host_local::{
    KernelControlPlugin, SqliteStoragePlugin, WasmtimeLoader, default_host_dispatch_policy,
};
use nacho_kernel::{
    BoxFuture, Caller, Context, Kernel, KernelError, Manifest, Payload, PluginInstance,
};
use serde_json::{Value, json};
use tokio::sync::Notify;
use tokio::time::{pause, timeout};

const RUNTIME: &str = "fixture.spin";
const PROVIDER: &str = "service.update_provider.fixture";
const HEALTHY: &str = "service.update_provider.healthy";
const HOST: &str = "fixture.host";
const SHORT: Duration = Duration::from_secs(1);

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

#[derive(Default)]
struct Probe {
    ctx: OnceLock<Context>,
    acknowledged: Notify,
    waiting: Notify,
    release: Notify,
    wait_calls: AtomicUsize,
    checked: Notify,
    applied: AtomicUsize,
}

impl Probe {
    fn context(&self) -> Result<&Context, KernelError> {
        self.ctx
            .get()
            .ok_or_else(|| KernelError::plugin("missing", "context"))
    }
}

impl PluginInstance for Probe {
    fn describe(&self) -> Manifest {
        Manifest {
            id: HOST.into(),
            version: "1".into(),
            provides: vec![HOST.into(), HEALTHY.into(), services::APP_UPDATE.into()],
            requires: Vec::new(),
        }
    }

    fn mount<'a>(&'a self, ctx: Context, _: Payload) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            for service in self.describe().provides {
                ctx.provide_service(service)?;
            }
            ctx.subscribe("fixture.relay")?;
            self.ctx.get_or_init(|| ctx);
            Ok(())
        })
    }

    fn on_event<'a>(&'a self, _: &'a str, data: Payload) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            self.context()?.call_service(HOST, "bounce", data).await?;
            Ok(())
        })
    }

    fn invoke_service_with_caller<'a>(
        &'a self,
        caller: &'a Caller,
        service: &'a str,
        method: &'a str,
        _: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move {
            let env = json!({"current_version":"0.1.20","install_kind":"app_image","self_update_supported":true});
            match (service, method) {
                (HOST, "wait") => {
                    self.wait_calls.fetch_add(1, Ordering::SeqCst);
                    self.waiting.notify_one();
                    self.release.notified().await;
                    Payload::json(&"resumed")
                }
                (HOST, "bounce") => self.context()?.emit("fixture.ack", Payload::empty()).await,
                (HOST, "ping") => {
                    self.acknowledged.notify_one();
                    Payload::json(&"ok")
                }
                (HEALTHY, "list") => Payload::json(&json!([{
                    "id":"second","label":"Second","target":"local","category":"Tool",
                    "status":"available","can_apply":true,"auto_update":false
                }])),
                (HEALTHY, "apply") => {
                    self.applied.fetch_add(1, Ordering::SeqCst);
                    Payload::json(&json!({"ok":true}))
                }
                (HEALTHY, "check") => {
                    assert!(matches!(caller, Caller::Plugin(_)));
                    self.checked.notify_one();
                    Payload::json(&json!({"ok":true}))
                }
                (services::APP_UPDATE, "get_environment") => Payload::json(&env),
                (services::APP_UPDATE, "check_update") => Payload::json(&json!({
                    "env":env, "update":{"current_version":"0.1.20","version":"0.1.21",
                    "target":"local","format":"appimage","download_url":"fixture"}
                })),
                _ => Err(KernelError::plugin("unknown", method)),
            }
        })
    }
}

fn fixture() -> TestResult<Vec<u8>> {
    common::build_wasm("crates/nacho-host-local/tests/fixtures/spin-service")
}

async fn setup() -> TestResult<(Kernel, Arc<Probe>, WasmtimeLoader)> {
    let policy = default_host_dispatch_policy()
        .with_method_timeout(HOST, "wait", None)
        .with_method_class(RUNTIME, "spin", nacho_kernel::CallClass::LongRunning);
    let loader = WasmtimeLoader::new(tokio::runtime::Handle::current())?;
    let kernel = Kernel::with_policy(policy);
    let probe = Arc::new(Probe::default());
    kernel
        .register_plugin(probe.clone(), Payload::empty())
        .await?;
    Ok((kernel, probe, loader))
}

async fn list(kernel: &Kernel) -> TestResult {
    let call = kernel.call_service(PROVIDER, "list", Payload::empty());
    let items: Value = timeout(SHORT, call).await??.parse_json()?;
    assert_eq!(items[0]["id"], "sample");
    Ok(())
}

async fn responsive(kernel: &Kernel) -> TestResult {
    list(kernel).await?;
    for method in ["pool_operation", "ui_action"] {
        let call = kernel.call_service(RUNTIME, method, Payload::empty());
        assert_eq!(timeout(SHORT, call).await??.parse_json::<String>()?, "ok");
    }
    Ok(())
}

async fn setup_updater() -> TestResult<(Kernel, Arc<Probe>, String)> {
    let (kernel, probe, loader) = setup().await?;
    kernel
        .register_plugin(
            Arc::new(SqliteStoragePlugin::in_memory()?),
            Payload::empty(),
        )
        .await?;
    kernel
        .register_plugin(
            Arc::new(KernelControlPlugin::new(kernel.clone())),
            Payload::empty(),
        )
        .await?;
    kernel
        .register_plugin(loader.load_async(&fixture()?).await?, Payload::empty())
        .await?;
    let bytes = common::build_wasm("plugins/app-updater")?;
    let updater = loader.load_async(&bytes).await?;
    let service = updater.describe().provides.remove(0);
    kernel.register_plugin(updater, Payload::empty()).await?;
    Ok((kernel, probe, service))
}

#[tokio::test]
async fn wasm_update_queue_hands_off_between_instances_after_a_blocked_check() -> TestResult {
    let (kernel, probe, service) = setup_updater().await?;
    let k = kernel.clone();
    let target = service.clone();
    let check = tokio::spawn(async move {
        k.call_service(&target, "check_now", Payload::empty()).await
    });
    timeout(SHORT, probe.waiting.notified()).await?;
    let req = Payload::json(&json!({
        "action_id":"apply_component","surface_id":"settings","service":service,"plugin_id":"fixture",
        "payload":{"key":format!("component:{HEALTHY}:second")}
    }))?;
    for _ in 0..2 {
        let call = kernel.call_service(&service, "ui_action", req.clone());
        let result = timeout(SHORT, call).await??.parse_json::<Value>()?;
        assert_eq!(result["ok"], true, "{result}");
        assert_eq!(result["message"], "Update queued.");
    }
    assert_eq!(probe.applied.load(Ordering::SeqCst), 0);
    probe.release.notify_one();
    timeout(SHORT, check).await???;
    timeout(SHORT, kernel.drain_events()).await?;
    assert_eq!(probe.applied.load(Ordering::SeqCst), 1);
    Ok(())
}

#[tokio::test]
async fn wasm_manual_check_offers_desktop_and_checks_siblings_while_one_provider_hangs()
-> TestResult {
    let (kernel, probe, service) = setup_updater().await?;
    pause();
    let k = kernel.clone();
    let target = service.clone();
    let req = Payload::json(&json!({
        "action_id":"check_updates","surface_id":"settings","service":service,"plugin_id":"fixture"
    }))?;
    let check = tokio::spawn(async move { k.call_service(&target, "ui_action", req).await });
    timeout(SHORT, probe.waiting.notified()).await?;
    timeout(SHORT, probe.checked.notified()).await?;
    let render = kernel.call_service(&service, "render_ui", Payload::json(&json!({}))?);
    let _ = timeout(SHORT, render).await??.parse_json::<Value>()?;
    assert!(!check.is_finished());
    let result = timeout(Duration::from_secs(31), check)
        .await???
        .parse_json::<Value>()?;
    assert_eq!(result["ok"], true);
    let render_after = kernel.call_service(&service, "render_ui", Payload::json(&json!({}))?);
    let surface = timeout(SHORT, render_after)
        .await??
        .parse_json::<Value>()?
        .to_string();
    assert!(surface.contains("v0.1.21 is available") && surface.contains("install_update"));
    let progress = kernel
        .call_service(&service, "progress", Payload::empty())
        .await?;
    assert!(progress.parse_json::<Value>()?.is_null());
    responsive(&kernel).await
}

#[tokio::test]
async fn cpu_limit_traps_a_long_running_spin_but_excludes_suspended_imports() -> TestResult {
    let (kernel, probe, loader) = setup().await?;
    kernel
        .register_plugin(loader.load_async(&fixture()?).await?, Payload::empty())
        .await?;
    let io = kernel.clone();
    let waiting =
        tokio::spawn(async move { io.call_service(RUNTIME, "run_turn", Payload::empty()).await });
    timeout(SHORT, probe.waiting.notified()).await?;
    let cpu = kernel.clone();
    let spinning =
        tokio::spawn(async move { cpu.call_service(RUNTIME, "spin", Payload::empty()).await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!spinning.is_finished());
    timeout(SHORT, kernel.call_service(HOST, "ping", Payload::empty())).await??;
    let result = timeout(Duration::from_secs(15), spinning).await??;
    assert!(
        matches!(&result, Err(KernelError::Plugin { code, .. }) if code == "wasm_cpu_limit"),
        "{result:?}"
    );
    assert!(!waiting.is_finished());
    probe.release.notify_one();
    let response = timeout(SHORT, waiting).await???;
    assert_eq!(response.parse_json::<String>()?, "resumed");
    responsive(&kernel).await
}

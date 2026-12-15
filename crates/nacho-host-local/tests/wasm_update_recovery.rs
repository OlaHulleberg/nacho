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
use tokio::time::{advance, pause, timeout};

const RUNTIME: &str = "fixture.spin";
const RUNTIME_SERVICE: &str = "service.runtime.fixture";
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
                    "id":"second","label":"Second","target":"local","category":"Tool","status":"current"
                }])),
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
    common::build_wasm_plugin(
        "crates/nacho-host-local/tests/fixtures/spin-service",
        "nacho_test_spin_service",
        "spin-service",
    )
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

async fn child_timeout(
    task: tokio::task::JoinHandle<Result<Payload, KernelError>>,
    seconds: u64,
) -> TestResult {
    let error = timeout(Duration::from_secs(seconds), task)
        .await??
        .err()
        .ok_or("expected timeout")?;
    assert!(
        matches!(&error, KernelError::Plugin { code, message }
        if code == "timeout" && message.contains(HOST)),
        "{error}"
    );
    Ok(())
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

#[tokio::test]
async fn timer_subscriber_survives_a_nested_event_returning_through_an_isolated_task() -> TestResult
{
    let (kernel, probe, loader) = setup().await?;
    kernel
        .register_plugin(loader.load_async(&fixture()?).await?, Payload::empty())
        .await?;
    pause();
    timeout(SHORT, kernel.emit("fixture.timer", Payload::empty())).await??;
    timeout(SHORT, probe.acknowledged.notified()).await?;
    responsive(&kernel).await
}

#[tokio::test]
async fn reads_bypass_a_busy_subscriber_and_aborted_calls_release_store_permits() -> TestResult {
    let (kernel, probe, loader) = setup().await?;
    kernel
        .register_plugin(loader.load_async(&fixture()?).await?, Payload::empty())
        .await?;
    pause();
    for (service, method, seconds) in [
        (PROVIDER, "apply", 600),
        (PROVIDER, "check", 30),
        (RUNTIME, "ui_action", 600),
    ] {
        let k = kernel.clone();
        let payload = Payload::json(&json!({"action_id":"update_item"}))?;
        let task = tokio::spawn(async move { k.call_service(service, method, payload).await });
        timeout(SHORT, probe.waiting.notified()).await?;
        list(&kernel).await?;
        assert!(!task.is_finished());
        let started = tokio::time::Instant::now();
        child_timeout(task, seconds).await?;
        assert!(started.elapsed() >= Duration::from_secs(seconds) - Duration::from_millis(100));
        responsive(&kernel).await?;
    }
    let k = kernel.clone();
    let event = tokio::spawn(async move { k.emit("fixture.wait", Payload::empty()).await });
    timeout(SHORT, probe.waiting.notified()).await?;
    list(&kernel).await?;
    advance(Duration::from_secs(600)).await;
    timeout(SHORT, event).await???;
    responsive(&kernel).await
}

#[tokio::test]
async fn retirement_timeout_cannot_pin_the_replacement_or_leak_the_old_store() -> TestResult {
    let (kernel, probe, loader) = setup().await?;
    let bytes = fixture()?;
    let old = loader.load_async(&bytes).await?;
    let retired = Arc::downgrade(&old);
    let new = loader.load_async(&bytes).await?;
    kernel.register_plugin(old, Payload::empty()).await?;
    pause();
    let k = kernel.clone();
    let task = tokio::spawn(async move {
        k.call_service(
            RUNTIME,
            "ui_action",
            Payload::json(&json!({"action_id":"update_item"}))?,
        )
        .await
    });
    timeout(SHORT, probe.waiting.notified()).await?;
    kernel
        .replace_batch(vec![new], Arc::new(()), async { Ok(()) }, || Ok(()))
        .await?;
    tokio::task::yield_now().await;
    advance(Duration::from_secs(11)).await;
    responsive(&kernel).await?;
    assert!(!task.is_finished());
    child_timeout(task, 589).await?;
    tokio::task::yield_now().await;
    assert!(retired.upgrade().is_none());
    responsive(&kernel).await
}

#[tokio::test]
async fn wasm_manual_check_offers_desktop_and_checks_siblings_while_one_provider_hangs()
-> TestResult {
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
    let bytes =
        common::build_wasm_plugin("plugins/app-updater", "nacho_app_updater", "app-updater")?;
    let updater = loader.load_async(&bytes).await?;
    let service = updater.describe().provides.remove(0);
    kernel.register_plugin(updater, Payload::empty()).await?;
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

#[test]
fn only_turn_actions_stream_and_only_managed_lists_use_the_interactive_lane() -> TestResult {
    let policy = default_host_dispatch_policy();
    let turn = Payload::json(&json!({"action_id":"send_prompt"}))?;
    let update = Payload::json(&json!({"action_id":"update_item"}))?;
    for (service, method) in [(RUNTIME, "ui_action"), (services::UI, "dispatch_action")] {
        assert_eq!(policy.timeout_for_input(service, method, &turn), None);
        assert_eq!(
            policy.timeout_for_input(service, method, &update),
            Some(Duration::from_secs(600))
        );
    }
    assert_eq!(
        policy.resolve_class(PROVIDER, "list"),
        nacho_kernel::CallClass::Interactive
    );
    assert_eq!(
        policy.resolve_class(RUNTIME, "list"),
        nacho_kernel::CallClass::Standard
    );
    assert_eq!(
        policy.resolve_class(PROVIDER, "apply"),
        nacho_kernel::CallClass::LongRunning
    );
    assert_eq!(
        policy.resolve_timeout(PROVIDER, "check"),
        Some(Duration::from_secs(30))
    );
    Ok(())
}

#[tokio::test]
async fn update_provider_check_and_apply_share_the_pool() -> TestResult {
    let (kernel, probe, loader) = setup().await?;
    kernel
        .register_plugin(loader.load_async(&fixture()?).await?, Payload::empty())
        .await?;
    pause();
    let k = kernel.clone();
    let stuck = tokio::spawn(async move {
        k.call_service(
            RUNTIME,
            "ui_action",
            Payload::json(&json!({"action_id":"update_item"}))?,
        )
        .await
    });
    timeout(SHORT, probe.waiting.notified()).await?;
    let fast = Payload::json(&json!({"fast":true}))?;
    for method in ["check", "apply"] {
        let call = kernel.call_service(PROVIDER, method, fast.clone());
        assert_eq!(timeout(SHORT, call).await??.parse_json::<String>()?, method);
    }
    assert!(!stuck.is_finished());
    child_timeout(stuck, 600).await?;
    responsive(&kernel).await
}

#[tokio::test]
async fn distinct_check_ids_and_runtime_reads_run_concurrently_without_starvation() -> TestResult {
    let (kernel, probe, loader) = setup().await?;
    kernel
        .register_plugin(loader.load_async(&fixture()?).await?, Payload::empty())
        .await?;
    pause();
    let k1 = kernel.clone();
    let slow_check = tokio::spawn(async move {
        k1.call_service(PROVIDER, "check", Payload::json(&json!({"id":"slow"}))?)
            .await
    });
    timeout(SHORT, probe.waiting.notified()).await?;
    assert_eq!(probe.wait_calls.load(Ordering::SeqCst), 1);

    let k2 = kernel.clone();
    let dup_check = tokio::spawn(async move {
        k2.call_service(PROVIDER, "check", Payload::json(&json!({"id":"slow"}))?)
            .await
    });
    timeout(SHORT, probe.waiting.notified()).await?;
    assert_eq!(probe.wait_calls.load(Ordering::SeqCst), 2);

    let fast_check = kernel.call_service(PROVIDER, "check", Payload::json(&json!({"id":"fast"}))?);
    assert_eq!(
        timeout(SHORT, fast_check).await??.parse_json::<String>()?,
        "check"
    );

    let k3 = kernel.clone();
    let slow_pool = tokio::spawn(async move {
        k3.call_service(
            RUNTIME_SERVICE,
            "pool_operation",
            Payload::json(&json!({"wait":true}))?,
        )
        .await
    });
    timeout(SHORT, probe.waiting.notified()).await?;
    assert_eq!(probe.wait_calls.load(Ordering::SeqCst), 3);

    let fast_pool = kernel.call_service(RUNTIME_SERVICE, "pool_operation", Payload::empty());
    assert_eq!(
        timeout(SHORT, fast_pool).await??.parse_json::<String>()?,
        "ok"
    );
    assert!(!slow_check.is_finished());
    assert!(!dup_check.is_finished());
    assert!(!slow_pool.is_finished());

    for task in [slow_check, dup_check] {
        child_timeout(task, 30).await?;
    }
    assert!(!slow_pool.is_finished());
    child_timeout(slow_pool, 571).await?;
    responsive(&kernel).await
}

#[tokio::test]
async fn runtime_turns_leave_capacity_for_events() -> TestResult {
    let (kernel, probe, loader) = setup().await?;
    kernel
        .register_plugin(loader.load_async(&fixture()?).await?, Payload::empty())
        .await?;
    for method in ["run_turn", "resume", "pool_operation"] {
        let k = kernel.clone();
        let input = if method == "pool_operation" {
            Payload::json(&json!({"wait":true}))?
        } else {
            Payload::empty()
        };
        let turn =
            tokio::spawn(async move { k.call_service(RUNTIME_SERVICE, method, input).await });
        timeout(Duration::from_secs(5), probe.waiting.notified()).await?;
        timeout(SHORT, kernel.emit("fixture.ack", Payload::empty())).await??;
        timeout(SHORT, probe.acknowledged.notified()).await?;
        assert!(!turn.is_finished());
        turn.abort();
        assert!(turn.await.is_err_and(|err| err.is_cancelled()));
    }
    Ok(())
}

#[tokio::test]
async fn trap_and_cancellation_discard_only_the_checked_out_store() -> TestResult {
    let (kernel, probe, loader) = setup().await?;
    let plugin = loader.load_async(&fixture()?).await?;
    let limit = plugin.max_concurrency().ok_or("missing Store limit")?;
    kernel.register_plugin(plugin, Payload::empty()).await?;
    pause();
    let mut blocked = Vec::new();
    for _ in 1..limit {
        let k = kernel.clone();
        blocked.push(tokio::spawn(async move {
            k.call_service(RUNTIME_SERVICE, "run_turn", Payload::empty())
                .await
        }));
        timeout(SHORT, probe.waiting.notified()).await?;
    }
    for _ in 0..limit {
        let trap = kernel.call_service(RUNTIME, "trap", Payload::empty());
        assert!(
            matches!(timeout(SHORT, trap).await?, Err(KernelError::Plugin {code, ..}) if code == "wasm_trap")
        );
        list(&kernel).await?;
    }
    let k = kernel.clone();
    let last = tokio::spawn(async move {
        k.call_service(RUNTIME_SERVICE, "run_turn", Payload::empty())
            .await
    });
    timeout(SHORT, probe.waiting.notified()).await?;
    let overflow = kernel.call_service_with_timeout(RUNTIME, "ping", Payload::empty(), Some(SHORT));
    assert!(matches!(
        overflow.await,
        Err(KernelError::CallTimeout { .. })
    ));
    last.abort();
    assert!(last.await.is_err_and(|error| error.is_cancelled()));
    list(&kernel).await?;
    timeout(Duration::from_secs(2), kernel.unload("test.spin-service")).await??;
    for task in blocked {
        assert!(!task.is_finished());
        task.abort();
    }
    Ok(())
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

mod common;

use std::error::Error;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use nacho_contracts::{services, topics};
use nacho_host_local::{
    KernelControlPlugin, SqliteStoragePlugin, WasmtimeLoader, default_host_dispatch_policy,
};
use nacho_kernel::{
    BoxFuture, Context, InterceptOutcome, Kernel, KernelError, Manifest, Payload, PluginInstance,
};
use serde_json::{Value, json};
use tokio::sync::Notify;
use tokio::time::{advance, pause, timeout};

const ENTRY: &str = "fixture.entry";
const PEER: &str = "fixture.open";
const SHELL: &str = "service.ui.shell";
const STARTUP: &str = "service.ui.onboarding";
const SHORT: Duration = Duration::from_secs(1);
type TestResult<T = ()> = Result<T, Box<dyn Error>>;

#[derive(Default)]
struct Probe {
    ctx: OnceLock<Context>,
    peer_locked: Notify,
    reading: Notify,
    inspected: Notify,
    inspect: std::sync::atomic::AtomicBool,
    entered: Notify,
    refreshed: Notify,
    block_update: std::sync::atomic::AtomicBool,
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
            id: ENTRY.into(),
            version: "1".into(),
            provides: vec![
                ENTRY.into(),
                SHELL.into(),
                services::HTTP.into(),
                services::RUNTIMES.into(),
            ],
            requires: vec![],
        }
    }

    fn mount<'a>(&'a self, ctx: Context, _: Payload) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            for service in self.describe().provides {
                ctx.provide_service(service)?;
            }
            ctx.intercept(topics::UI_UPDATED, 0)?;
            ctx.subscribe(topics::UI_SLOT_UPDATED)?;
            self.ctx.get_or_init(|| ctx);
            Ok(())
        })
    }

    fn on_event<'a>(&'a self, _: &'a str, _: Payload) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            self.refreshed.notify_one();
            Ok(())
        })
    }

    fn on_intercept<'a>(
        &'a self,
        _: &'a str,
        data: Payload,
    ) -> BoxFuture<'a, Result<InterceptOutcome, KernelError>> {
        Box::pin(async move {
            use std::sync::atomic::Ordering;
            if self.block_update.swap(false, Ordering::Relaxed) {
                self.reading.notify_one();
                std::future::pending::<()>().await;
            }
            if self.inspect.swap(false, Ordering::Relaxed) {
                self.reading.notify_one();
                self.context()?
                    .call_service(PEER, "whoami", Payload::empty())
                    .await?;
                self.entered.notify_one();
                self.inspected.notified().await;
            }
            Ok(InterceptOutcome::Pass(data))
        })
    }

    fn invoke_service<'a>(
        &'a self,
        _: &'a str,
        method: &'a str,
        _: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move {
            match method {
                "inspect" => {
                    self.inspect
                        .store(true, std::sync::atomic::Ordering::Relaxed);
                    self.peer_locked.notify_one();
                    self.reading.notified().await;
                    let result = self
                        .context()?
                        .call_service(services::PLUGIN_REPOS, "operations", Payload::empty())
                        .await;
                    self.inspected.notify_one();
                    result
                }
                "register_slot_provider" | "set_default" => Ok(Payload::empty()),
                "list_extensions" => Payload::json(&json!({"slot_providers":[{
                    "plugin_id":ENTRY,"service":ENTRY,"slot":"onboarding:entry",
                    "metadata":{"runtime_id":"fixture","label":"Fixture","icon":"cloud"}
                }]})),
                "ui_action" => {
                    self.entered.notify_one();
                    std::future::pending().await
                }
                _ => Err(KernelError::plugin("unknown", method)),
            }
        })
    }
}

async fn setup() -> TestResult<(Kernel, Arc<Probe>, WasmtimeLoader)> {
    let policy = default_host_dispatch_policy().with_method_timeout(ENTRY, "ui_action", None);
    let kernel = Kernel::with_policy(policy);
    let loader = WasmtimeLoader::new(tokio::runtime::Handle::current())?;
    let probe = Arc::new(Probe::default());
    kernel
        .register_plugin(probe.clone(), Payload::empty())
        .await?;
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
    Ok((kernel, probe, loader))
}

#[tokio::test]
async fn operations_sees_the_live_install_while_the_installer_waits_for_a_wasm_peer() -> TestResult
{
    let (kernel, probe, loader) = setup().await?;
    assert_eq!(
        kernel
            .dispatch_policy()
            .resolve_class(services::PLUGIN_REPOS, "operations"),
        nacho_kernel::CallClass::Interactive
    );
    let peer = common::build_wasm_plugin(
        "crates/nacho-host-local/tests/fixtures/caller-identity",
        "nacho_test_caller_identity",
        "caller-identity",
    )?;
    let repos =
        common::build_wasm_plugin("plugins/plugin-repos", "nacho_plugin_repos", "plugin-repos")?;
    kernel
        .register_plugin(loader.load_async(&peer).await?, Payload::empty())
        .await?;
    let instance = loader.load_async(&repos).await?;
    assert!(instance.max_concurrency().is_some_and(|limit| limit > 1));
    kernel.register_plugin(instance, Payload::empty()).await?;
    pause();
    let k = kernel.clone();
    let request = Payload::json(&json!({"service":ENTRY,"method":"inspect","input":null}))?;
    let read = tokio::spawn(async move { k.call_service(PEER, "forward", request).await });
    timeout(SHORT, probe.peer_locked.notified()).await?;
    let input = Payload::json(&json!({"plugin_id":"missing"}))?;
    let install = kernel.call_service(services::PLUGIN_REPOS, "install_plugin", input);
    let result = timeout(SHORT, install).await?;
    assert!(matches!(result, Err(KernelError::Plugin { code, .. }) if code == "plugin_not_found"));
    timeout(SHORT, probe.entered.notified()).await?;
    let active: Value = timeout(SHORT, read).await???.parse_json()?;
    assert_eq!(active["updating"], json!(["missing"]));
    let idle: Value = kernel
        .call_service(services::PLUGIN_REPOS, "operations", Payload::empty())
        .await?
        .parse_json()?;
    assert_eq!(idle["updating"], json!([]));
    assert_eq!(active["revision"], idle["revision"]);
    Ok(())
}

#[tokio::test]
async fn timed_out_install_releases_operations_and_allows_retry() -> TestResult {
    let (kernel, probe, loader) = setup().await?;
    let repos =
        common::build_wasm_plugin("plugins/plugin-repos", "nacho_plugin_repos", "plugin-repos")?;
    kernel
        .register_plugin(loader.load_async(&repos).await?, Payload::empty())
        .await?;
    probe
        .block_update
        .store(true, std::sync::atomic::Ordering::Relaxed);
    pause();
    let input = Payload::json(&json!({"plugin_id":"missing"}))?;
    let retry = input.clone();
    let k = kernel.clone();
    let install = tokio::spawn(async move {
        k.call_service(services::PLUGIN_REPOS, "install_plugin", input)
            .await
    });
    timeout(SHORT, probe.reading.notified()).await?;
    let operations = || kernel.call_service(services::PLUGIN_REPOS, "operations", Payload::empty());
    let active: Value = timeout(SHORT, operations()).await??.parse_json()?;
    assert_eq!(active["updating"], json!(["missing"]));
    advance(Duration::from_secs(600)).await;
    assert!(matches!(
        timeout(SHORT, install).await??,
        Err(KernelError::CallTimeout { .. })
    ));
    let idle: Value = timeout(SHORT, operations()).await??.parse_json()?;
    assert_eq!(idle["updating"], json!([]));
    let result = kernel
        .call_service(services::PLUGIN_REPOS, "install_plugin", retry)
        .await;
    assert!(matches!(result, Err(KernelError::Plugin { code, .. }) if code == "plugin_not_found"));
    Ok(())
}

async fn render(kernel: &Kernel) -> TestResult<String> {
    let call = kernel.call_service(STARTUP, "render_ui", Payload::empty());
    Ok(timeout(SHORT, call)
        .await??
        .parse_json::<Value>()?
        .to_string())
}

fn action(id: &str) -> Result<Payload, KernelError> {
    Payload::json(
        &json!({"service":STARTUP,"plugin_id":"fixture","surface_id":"startup","action_id":id,"payload":{}}),
    )
}

#[tokio::test]
async fn cancelled_wasm_action_clears_progress_and_invalidates_the_rendered_spinner() -> TestResult
{
    let (kernel, probe, loader) = setup().await?;
    let bytes = common::build_wasm(
        "plugins/ui-onboarding",
        "nacho_ui_onboarding",
        "ui-streaming",
        "release",
        &["--release", "--locked"],
    )?;
    kernel
        .register_plugin(loader.load_async(&bytes).await?, Payload::empty())
        .await?;
    let mut req = json!({"namespace":"ui_onboarding","key":"flow","value":{
        "page":"Existing","entry":ENTRY,"account":{"account_id":"abc"},"use_cli":false,"progress":"stale"
    }});
    kernel
        .call_service(services::STORAGE, "kv_put", Payload::json(&req)?)
        .await?;
    pause();
    assert!(render(&kernel).await?.contains("Sync & Continue"));
    let k = kernel.clone();
    let task =
        tokio::spawn(async move { k.call_service(STARTUP, "ui_action", action("sync")?).await });
    timeout(SHORT, probe.entered.notified()).await?;
    timeout(SHORT, probe.refreshed.notified()).await?;
    assert!(render(&kernel).await?.contains("Enrolling this device"));
    req["value"] = Value::Null;
    let saved: Value = kernel
        .call_service(services::STORAGE, "kv_get", Payload::json(&req)?)
        .await?
        .parse_json()?;
    assert!(saved["value"].get("progress").is_none());
    task.abort();
    assert!(task.await.is_err_and(|error| error.is_cancelled()));
    timeout(SHORT, probe.refreshed.notified()).await?;
    assert!(render(&kernel).await?.contains("Sync & Continue"));
    let local: Value = kernel
        .call_service(STARTUP, "ui_action", action("local")?)
        .await?
        .parse_json()?;
    assert_eq!(local["ok"], true);
    Ok(())
}

use std::error::Error;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use nacho_contracts::accounts::ListAccountsRes;
use nacho_contracts::services;
use nacho_host_local::WasmtimeLoader;
use nacho_host_local::capabilities::SqliteStoragePlugin;
use nacho_kernel::{
    BoxFuture, Context, Kernel, KernelError, Manifest, Payload, PluginInstance, PluginState,
};

struct RecordingStorage {
    inner: SqliteStoragePlugin,
    callers: Arc<Mutex<Vec<Option<String>>>>,
}

impl PluginInstance for RecordingStorage {
    fn describe(&self) -> Manifest {
        self.inner.describe()
    }

    fn mount<'a>(&'a self, ctx: Context, config: Payload) -> BoxFuture<'a, Result<(), KernelError>> {
        self.inner.mount(ctx, config)
    }

    fn unmount<'a>(&'a self) -> BoxFuture<'a, Result<(), KernelError>> {
        self.inner.unmount()
    }

    fn invoke_service_from<'a>(
        &'a self,
        caller: Option<&'a str>,
        service: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        self.callers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(caller.map(str::to_owned));
        self.inner.invoke_service_from(caller, service, method, input)
    }
}

fn repo_root() -> Result<PathBuf, Box<dyn Error>> {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .ok_or_else(|| "cannot resolve repo root".into())
}

fn build_wasm_plugin(
    plugin_dir: &str,
    artifact_name: &str,
    out_tag: &str,
) -> Result<Vec<u8>, Box<dyn Error>> {
    let root = repo_root()?;
    let manifest = root.join("plugins").join(plugin_dir).join("Cargo.toml");
    let target_dir = root.join("target").join("wasm-test-builds").join(out_tag);

    let output = Command::new("cargo")
        .arg("build")
        .arg("--manifest-path")
        .arg(&manifest)
        .arg("--target")
        .arg("wasm32-wasip2")
        .arg("--target-dir")
        .arg(&target_dir)
        .output()?;
    if !output.status.success() {
        return Err(format!(
            "failed to build wasm plugin {plugin_dir} ({out_tag}):\n{}",
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }

    let wasm_path = target_dir
        .join("wasm32-wasip2")
        .join("debug")
        .join(format!("{artifact_name}.wasm"));
    Ok(std::fs::read(&wasm_path)?)
}

async fn list_accounts(kernel: &Kernel) -> Result<ListAccountsRes, Box<dyn Error>> {
    let res = kernel
        .call_service(services::ACCOUNTS, "list", Payload::empty())
        .await?;
    Ok(res.parse_json()?)
}

#[tokio::test(flavor = "multi_thread")]
async fn wasm_reactive_di_hotswap_toggle_and_zero_leak() -> Result<(), Box<dyn Error>> {
    let accounts_wasm = build_wasm_plugin("accounts", "nacho_accounts", "accounts")?;

    let loader = Arc::new(WasmtimeLoader::new(tokio::runtime::Handle::current())?);
    let kernel = Kernel::with_loader(loader);

    let plugin_id = kernel.load_bytes(&accounts_wasm, Payload::empty()).await?;
    assert_eq!(plugin_id, "nacho.accounts");
    assert_eq!(
        kernel.status().plugins[0].state,
        PluginState::Pending {
            missing: vec![services::STORAGE.to_owned()]
        }
    );

    let storage_callers = Arc::new(Mutex::new(Vec::new()));
    let storage = RecordingStorage {
        inner: SqliteStoragePlugin::in_memory()?,
        callers: Arc::clone(&storage_callers),
    };
    let storage_id = kernel
        .register_plugin(Arc::new(storage), Payload::empty())
        .await?;
    assert!(list_accounts(&kernel).await?.accounts.is_empty());
    let seen = storage_callers.lock().unwrap_or_else(|e| e.into_inner()).clone();
    assert!(!seen.is_empty() && seen.iter().all(|c| c.as_deref() == Some("nacho.accounts")));

    kernel
        .reload_bytes(&plugin_id, &accounts_wasm, None)
        .await?;
    assert!(list_accounts(&kernel).await?.accounts.is_empty());

    kernel.disable(&plugin_id).await?;
    assert!(
        kernel
            .status()
            .plugins
            .iter()
            .any(|p| p.id == plugin_id && p.state == PluginState::Disabled)
    );
    assert!(list_accounts(&kernel).await.is_err());

    kernel.enable(&plugin_id).await?;
    assert!(list_accounts(&kernel).await?.accounts.is_empty());

    kernel.unload(&plugin_id).await?;
    kernel.unload(&storage_id).await?;
    let st_end = kernel.status();
    assert_eq!(st_end.active_services.len(), 0);
    assert_eq!(st_end.active_subscriptions, 0);
    assert_eq!(st_end.active_interceptors, 0);
    assert_eq!(st_end.active_scopes, 0);
    assert_eq!(st_end.active_handles, 0);
    Ok(())
}

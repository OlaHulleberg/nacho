use std::error::Error;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use nacho_accounts::AccountsNativePlugin;
use nacho_contracts::accounts::ListAccountsRes;
use nacho_contracts::services;
use nacho_contracts::storage::KvGetReq;
use nacho_host_local::WasmtimeLoader;
use nacho_host_local::capabilities::SqliteStoragePlugin;
use nacho_kernel::{BoxFuture, Context, Kernel, KernelError, Manifest, Payload, PluginInstance};
use nacho_sdk::PluginCtx;

struct StorageCallerProbe {
    inner: SqliteStoragePlugin,
    ctx: Mutex<Option<Context>>,
    ctx_callers: Arc<Mutex<Vec<Option<String>>>>,
    sdk_callers: Arc<Mutex<Vec<Option<String>>>>,
}

impl StorageCallerProbe {
    fn new(
        inner: SqliteStoragePlugin,
        ctx_callers: Arc<Mutex<Vec<Option<String>>>>,
        sdk_callers: Arc<Mutex<Vec<Option<String>>>>,
    ) -> Self {
        Self {
            inner,
            ctx: Mutex::new(None),
            ctx_callers,
            sdk_callers,
        }
    }
}

impl PluginInstance for StorageCallerProbe {
    fn describe(&self) -> Manifest {
        self.inner.describe()
    }

    fn mount<'a>(&'a self, ctx: Context, config: Payload) -> BoxFuture<'a, Result<(), KernelError>> {
        *self.ctx.lock().unwrap_or_else(|e| e.into_inner()) = Some(ctx.clone());
        self.inner.mount(ctx, config)
    }

    fn unmount<'a>(&'a self) -> BoxFuture<'a, Result<(), KernelError>> {
        *self.ctx.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.inner.unmount()
    }

    fn invoke_service<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        let ctx_caller = self
            .ctx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .and_then(Context::caller_id);
        let sdk_caller = PluginCtx.caller_id();
        self.ctx_callers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(ctx_caller);
        self.sdk_callers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(sdk_caller);
        self.inner.invoke_service(service, method, input)
    }
}

fn repo_root() -> Result<PathBuf, Box<dyn Error>> {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .ok_or_else(|| "cannot resolve repo root".into())
}

fn build_accounts_wasm() -> Result<Vec<u8>, Box<dyn Error>> {
    let root = repo_root()?;
    let manifest = root.join("plugins/accounts/Cargo.toml");
    let target_dir = root.join("target/wasm-test-builds/accounts-parity");
    let output = Command::new("cargo")
        .args(["build", "--manifest-path"])
        .arg(&manifest)
        .args(["--target", "wasm32-wasip2", "--target-dir"])
        .arg(&target_dir)
        .output()?;
    if !output.status.success() {
        return Err(format!(
            "failed to build accounts wasm:\n{}",
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    Ok(std::fs::read(
        target_dir.join("wasm32-wasip2/debug/nacho_accounts.wasm"),
    )?)
}

async fn run_accounts_list(kernel: &Kernel) -> Result<(), Box<dyn Error>> {
    let res = kernel
        .call_service(services::ACCOUNTS, "list", Payload::empty())
        .await?;
    let listed: ListAccountsRes = res.parse_json()?;
    assert!(listed.accounts.is_empty());
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn same_plugin_reports_identical_caller_id_on_native_and_wasm() -> Result<(), Box<dyn Error>> {
    let ctx_callers = Arc::new(Mutex::new(Vec::new()));
    let sdk_callers = Arc::new(Mutex::new(Vec::new()));
    let loader = Arc::new(WasmtimeLoader::new(tokio::runtime::Handle::current())?);
    let kernel = Kernel::with_loader(loader);
    let storage = StorageCallerProbe::new(
        SqliteStoragePlugin::in_memory()?,
        Arc::clone(&ctx_callers),
        Arc::clone(&sdk_callers),
    );
    let _ = kernel
        .register_plugin(Arc::new(storage), Payload::empty())
        .await?;

    let direct_req = Payload::json(&KvGetReq {
        namespace: "parity".to_owned(),
        key: "k".to_owned(),
    })?;
    let _ = kernel
        .call_service(services::STORAGE, "kv_get", direct_req)
        .await?;
    assert_eq!(*ctx_callers.lock().unwrap_or_else(|e| e.into_inner()), vec![None]);
    assert_eq!(*sdk_callers.lock().unwrap_or_else(|e| e.into_inner()), vec![None]);

    ctx_callers.lock().unwrap_or_else(|e| e.into_inner()).clear();
    sdk_callers.lock().unwrap_or_else(|e| e.into_inner()).clear();
    let native_id = kernel
        .register_plugin(Arc::new(AccountsNativePlugin::new()), Payload::empty())
        .await?;
    run_accounts_list(&kernel).await?;
    let native_ctx = ctx_callers.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let native_sdk = sdk_callers.lock().unwrap_or_else(|e| e.into_inner()).clone();
    assert!(!native_ctx.is_empty());
    assert!(native_ctx.iter().all(|c| c.as_deref() == Some("nacho.accounts")));
    assert_eq!(native_ctx, native_sdk);
    kernel.unload(&native_id).await?;

    ctx_callers.lock().unwrap_or_else(|e| e.into_inner()).clear();
    sdk_callers.lock().unwrap_or_else(|e| e.into_inner()).clear();
    let wasm_bytes = build_accounts_wasm()?;
    let wasm_id = kernel.load_bytes(&wasm_bytes, Payload::empty()).await?;
    run_accounts_list(&kernel).await?;
    let wasm_ctx = ctx_callers.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let wasm_sdk = sdk_callers.lock().unwrap_or_else(|e| e.into_inner()).clone();
    assert_eq!(wasm_ctx, native_ctx);
    assert_eq!(wasm_sdk, native_sdk);
    kernel.unload(&wasm_id).await?;
    Ok(())
}

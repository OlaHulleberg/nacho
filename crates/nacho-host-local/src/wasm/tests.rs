use super::*;
use nacho_kernel::Kernel;
use std::path::Path;
use std::process::Command;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn compile_guest(target: &str) -> TestResult<Vec<u8>> {
    let output = Command::new(env!("CARGO"))
        .args([
            "build",
            "--locked",
            "--target",
            target,
            "-p",
            "nacho-sdk",
            "--features",
            "core",
            "--message-format=json",
        ])
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut rustc = Command::new("rustc");
    let mut artifact = None;
    for line in std::str::from_utf8(&output.stdout)?.lines() {
        let record: serde_json::Value = serde_json::from_str(line)?;
        let Some(files) = record["filenames"].as_array() else {
            continue;
        };
        for file in files.iter().filter_map(serde_json::Value::as_str) {
            let path = Path::new(file);
            let Some(parent) = path.parent() else {
                continue;
            };
            rustc.arg("-L").arg(parent);
            if path.ends_with("libnacho_sdk.rlib") {
                rustc.arg("--extern").arg(format!("nacho_sdk={file}"));
                artifact = Some(parent.join("core_probe.wasm"));
            }
        }
    }
    let wasm = artifact.ok_or("Missing SDK build artifact")?;
    let status = rustc
        .args([
            "--edition=2024",
            "--crate-type=cdylib",
            "--target",
            target,
            "-Cstrip=debuginfo",
            "src/wasm/tests/guest.rs",
            "-o",
        ])
        .arg(&wasm)
        .status()?;
    assert!(status.success());
    Ok(std::fs::read(wasm)?)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn core_plugin_lifecycle() -> TestResult {
    let bytes = core_guest();
    assert!(is_core_module(bytes));
    exercise_plugin(bytes).await
}

pub(crate) fn core_guest() -> &'static [u8] {
    static GUEST: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
    GUEST.get_or_init(|| compile_guest("wasm32-unknown-unknown").unwrap())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn component_plugin_lifecycle() -> TestResult {
    let bytes = compile_guest("wasm32-wasip2")?;
    assert!(is_component_module(&bytes));
    exercise_plugin(&bytes).await
}

async fn exercise_plugin(bytes: &[u8]) -> TestResult {
    let loader = WasmtimeLoader::new(tokio::runtime::Handle::current())?;
    let instance = loader.load_async(bytes).await?;
    assert_eq!(instance.describe().id, "probe");
    assert_eq!(loader.load(bytes)?.describe().id, "probe");
    let kernel = Kernel::new();
    let storage = Arc::new(crate::SqliteStoragePlugin::in_memory()?);
    kernel.register_plugin(storage, Payload::empty()).await?;
    kernel
        .register_plugin(instance.clone(), Payload::empty())
        .await?;
    let binary = Payload {
        content_type: "application/octet-stream".into(),
        body: vec![0, 255, 1],
    };
    let echoed = kernel
        .call_service("service.probe", "echo", binary.clone())
        .await?;
    assert_eq!(echoed, binary);
    kernel
        .emit("probe.update", Payload::json(&"updated")?)
        .await?;
    kernel.drain_events().await;
    let result = kernel
        .call_service("service.probe", "read", Payload::empty())
        .await?;
    assert_eq!(result.parse_json::<String>()?, "updated");
    instance.unmount().await?;
    kernel.unload("probe").await?;
    assert!(!kernel.has_plugin("probe"));
    Ok(())
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn on_pthread_stack() -> bool {
    let marker = 0usize;
    let sp = (&raw const marker) as usize;
    let mut attr = std::mem::MaybeUninit::<libc::pthread_attr_t>::uninit();
    unsafe {
        if libc::pthread_getattr_np(libc::pthread_self(), attr.as_mut_ptr()) != 0 {
            return false;
        }
        let mut attr = attr.assume_init();
        let mut base = std::ptr::null_mut();
        let mut size = 0usize;
        let ok = libc::pthread_attr_getstack(&attr, &mut base, &mut size) == 0;
        libc::pthread_attr_destroy(&mut attr);
        let start = base as usize;
        ok && sp >= start && sp < start.saturating_add(size)
    }
}

#[cfg(target_os = "linux")]
struct StackCheckStorage(std::sync::atomic::AtomicBool);

#[cfg(target_os = "linux")]
impl nacho_kernel::PluginInstance for StackCheckStorage {
    fn describe(&self) -> nacho_kernel::Manifest {
        nacho_kernel::Manifest {
            id: "test.stack-check-storage".into(),
            version: "0.1.0".into(),
            provides: vec![nacho_contracts::services::STORAGE.into()],
            requires: vec![],
        }
    }

    fn mount<'a>(
        &'a self,
        ctx: nacho_kernel::Context,
        _: Payload,
    ) -> nacho_kernel::BoxFuture<'a, Result<(), nacho_kernel::KernelError>> {
        Box::pin(async move {
            ctx.provide_service(nacho_contracts::services::STORAGE)?;
            Ok(())
        })
    }

    fn invoke_service<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
        _: Payload,
    ) -> nacho_kernel::BoxFuture<'a, Result<Payload, nacho_kernel::KernelError>> {
        Box::pin(async move {
            if !on_pthread_stack() {
                self.0.store(false, std::sync::atomic::Ordering::SeqCst);
            }
            Payload::json(&serde_json::json!({ "value": null }))
        })
    }
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wasm_host_calls_run_on_os_pthread_stack() -> TestResult {
    for bytes in [core_guest().to_vec(), compile_guest("wasm32-wasip2")?] {
        let loader = WasmtimeLoader::new(tokio::runtime::Handle::current())?;
        let instance = loader.load_async(&bytes).await?;
        let kernel = Kernel::new();
        let storage = Arc::new(StackCheckStorage(std::sync::atomic::AtomicBool::new(true)));
        kernel.register_plugin(storage.clone(), Payload::empty()).await?;
        kernel.register_plugin(instance, Payload::empty()).await?;
        assert!(
            storage.0.load(std::sync::atomic::Ordering::SeqCst),
            "WASM host service call ran off the OS pthread stack"
        );
        kernel.unload("probe").await?;
    }
    Ok(())
}

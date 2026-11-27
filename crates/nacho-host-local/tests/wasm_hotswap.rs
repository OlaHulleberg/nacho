use std::error::Error;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use nacho_host_local::WasmtimeLoader;
use nacho_kernel::{Kernel, KernelError, Payload, PluginState};
use serde_json::{Value, json};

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
    features: &[&str],
    out_tag: &str,
) -> Result<Vec<u8>, Box<dyn Error>> {
    let root = repo_root()?;
    let manifest = root.join("plugins").join(plugin_dir).join("Cargo.toml");
    let target_dir = root.join("target").join("wasm-test-builds").join(out_tag);

    let mut cmd = Command::new("cargo");
    cmd.arg("build")
        .arg("--manifest-path")
        .arg(&manifest)
        .arg("--target")
        .arg("wasm32-wasip2")
        .arg("--target-dir")
        .arg(&target_dir);
    if !features.is_empty() {
        cmd.args(["--features", &features.join(",")]);
    }

    let output = cmd.output()?;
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

async fn say_hi(kernel: &Kernel, name: &str) -> Result<Value, Box<dyn Error>> {
    let payload = Payload::json(&json!({ "name": name }))?;
    let res = kernel.call_service("service.caller", "say_hi", payload).await?;
    Ok(res.parse_json()?)
}

async fn transform(kernel: &Kernel, text: &str) -> Result<String, Box<dyn Error>> {
    let res = kernel.emit("demo.transform", Payload::json(&text)?).await?;
    Ok(res.parse_json()?)
}

#[tokio::test(flavor = "multi_thread")]
async fn wasm_reactive_di_hotswap_rollback_and_zero_leak() -> Result<(), Box<dyn Error>> {
    let caller_wasm = build_wasm_plugin("example-caller", "example_caller", &[], "caller")?;
    let greeter_v1 = build_wasm_plugin("example-greeter", "example_greeter", &[], "greeter_v1")?;
    let greeter_v2 = build_wasm_plugin("example-greeter", "example_greeter", &["v2"], "greeter_v2")?;
    let greeter_broken = build_wasm_plugin(
        "example-greeter",
        "example_greeter",
        &["v2", "fail-mount"],
        "greeter_broken",
    )?;

    let loader = Arc::new(WasmtimeLoader::new(tokio::runtime::Handle::current())?);
    let kernel = Kernel::with_loader(loader);

    kernel.load_bytes(&caller_wasm, Payload::empty()).await?;
    assert_eq!(
        kernel.status().plugins[0].state,
        PluginState::Pending {
            missing: vec!["service.greeter".into()]
        }
    );

    kernel.load_bytes(&greeter_v1, Payload::empty()).await?;
    assert_eq!(say_hi(&kernel, "Nacho").await?["greeter_version"], "1.0.0");
    assert_eq!(transform(&kernel, "hello").await?, "hello [intercepted:v1]");

    kernel
        .reload_bytes("example.greeter", &greeter_v2, None)
        .await?;
    let res_v2 = say_hi(&kernel, "Nacho").await?;
    assert_eq!(res_v2["greeter_version"], "2.0.0");
    assert_eq!(
        res_v2["loud_greeting"],
        "MEOW FROM NACHO V2 (HOT-SWAPPED!), NACHO!"
    );
    assert_eq!(transform(&kernel, "hello").await?, "hello [intercepted:v2]");

    let st_swap = kernel.status();
    assert_eq!(st_swap.active_subscriptions, 1);
    assert_eq!(st_swap.active_interceptors, 1);
    assert_eq!(st_swap.active_scopes, 2);

    let err = kernel
        .reload_bytes("example.greeter", &greeter_broken, None)
        .await
        .unwrap_err();
    assert!(matches!(err, KernelError::Plugin { .. }));
    assert_eq!(say_hi(&kernel, "Nacho").await?["greeter_version"], "2.0.0");

    kernel.unload("example.greeter").await?;
    let st_end = kernel.status();
    assert_eq!(st_end.active_services.len(), 0);
    assert_eq!(st_end.active_subscriptions, 0);
    assert_eq!(st_end.active_interceptors, 0);
    assert_eq!(st_end.active_scopes, 0);
    assert_eq!(st_end.active_handles, 0);
    Ok(())
}

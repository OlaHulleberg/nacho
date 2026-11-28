use std::error::Error;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use nacho_contracts::accounts::ListAccountsRes;
use nacho_contracts::services;
use nacho_host_local::WasmtimeLoader;
use nacho_host_local::capabilities::SqliteStoragePlugin;
use nacho_kernel::{Kernel, Payload, PluginState};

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

    let storage_id = kernel
        .register_plugin(Arc::new(SqliteStoragePlugin::in_memory()?), Payload::empty())
        .await?;
    assert!(list_accounts(&kernel).await?.accounts.is_empty());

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

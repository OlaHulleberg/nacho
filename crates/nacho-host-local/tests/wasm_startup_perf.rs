#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::error::Error;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use nacho_contracts::protocol::PersistedPluginsRes;
use nacho_contracts::services;
use nacho_contracts::storage::KvPutReq;
use nacho_contracts::ui::UiSnapshot;
use nacho_host_local::boot_full_kernel_with_options;
use nacho_kernel::{Kernel, Payload};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

fn temp_db_path(label: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!(
        "nacho-test-{label}-{}-{nanos}.sqlite",
        std::process::id()
    ))
}

fn cleanup_db(path: &PathBuf) {
    let _ = std::fs::remove_file(path);
    let _ = std::fs::remove_file(format!("{}-wal", path.display()));
    let _ = std::fs::remove_file(format!("{}-shm", path.display()));
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

async fn set_auto_update(kernel: &Kernel, enabled: bool) -> Result<(), Box<dyn Error>> {
    let input = Payload::json(&KvPutReq {
        namespace: "app_updater".to_owned(),
        key: "state".to_owned(),
        value: json!({"auto_update": enabled}),
    })?;
    kernel
        .call_service(services::STORAGE, "kv_put", input)
        .await?;
    Ok(())
}

async fn cancel_background_timers(kernel: &Kernel) -> Result<(), Box<dyn Error>> {
    for owner in ["nacho.app-updater", "nacho.acp-remote", "nacho.github"] {
        let input = Payload::json(&json!({ "owner_plugin_id": owner }))?;
        let _: Value = kernel
            .call_service(services::TIMER, "cancel_owner", input)
            .await?
            .parse_json()?;
    }
    kernel.drain_events().await;
    Ok(())
}

async fn boot_seed_kernel(db: &std::path::Path) -> Result<Kernel, Box<dyn Error>> {
    let (kernel, _) = boot_full_kernel_with_options(Some(db), true).await?;
    cancel_background_timers(&kernel).await?;
    set_auto_update(&kernel, false).await?;
    Ok(kernel)
}

async fn seed_legacy_wasm_record(
    kernel: &Kernel,
    plugin_id: &str,
    bytes: &[u8],
) -> Result<(), Box<dyn Error>> {
    let value = json!({
        "plugin_id": plugin_id,
        "wasm_base64": STANDARD.encode(bytes),
        "sha256": sha256_hex(bytes),
        "size_bytes": bytes.len() as u64,
    });
    let req = Payload::json(&KvPutReq {
        namespace: "kernel_wasm".to_owned(),
        key: plugin_id.to_owned(),
        value,
    })?;
    kernel.call_service(services::STORAGE, "kv_put", req).await?;
    Ok(())
}

async fn get_snapshot(kernel: &Kernel) -> Result<UiSnapshot, Box<dyn Error>> {
    let req = Payload::json(&json!({ "include_surfaces": false }))?;
    let res = kernel.call_service(services::UI, "get_snapshot", req).await?;
    Ok(res.parse_json()?)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reentrant_ui_wasm_plugins_boot_and_render_without_deadlock() -> Result<(), Box<dyn Error>>
{
    let shell_wasm = common::build_wasm("plugins/ui-shell")?;
    let sidebar_wasm = common::build_wasm("plugins/ui-sidebar")?;
    let repos_wasm = common::build_wasm("plugins/plugin-repos")?;

    let db = temp_db_path("reentrant-ui-wasm");
    {
        let seed_kernel = boot_seed_kernel(&db).await?;
        seed_legacy_wasm_record(&seed_kernel, "nacho.ui.shell", &shell_wasm).await?;
        seed_legacy_wasm_record(&seed_kernel, "nacho.ui.sidebar", &sidebar_wasm).await?;
        seed_legacy_wasm_record(&seed_kernel, "nacho.plugin-repos", &repos_wasm).await?;
    }

    let (kernel, _rpc) = boot_full_kernel_with_options(Some(&db), false).await?;

    let started_list = Instant::now();
    let persisted: PersistedPluginsRes = kernel
        .call_service(services::KERNEL_CONTROL, "list_persisted", Payload::empty())
        .await?
        .parse_json()?;
    assert_eq!(persisted.plugins.len(), 3);
    assert!(started_list.elapsed() < Duration::from_millis(5));

    let started_chat = Instant::now();
    let chat_snap = get_snapshot(&kernel).await?;
    assert!(chat_snap.root.is_some());
    assert!(started_chat.elapsed() < Duration::from_secs(2));

    let set_plugins = Payload::json(&json!({
        "surface_id": "test",
        "plugin_id": "nacho.ui.shell",
        "service": "service.ui.shell",
        "action_id": "set_view",
        "payload": { "view": "plugins" }
    }))?;
    kernel
        .call_service(services::UI, "dispatch_action", set_plugins)
        .await?;

    let started_plugins = Instant::now();
    let plugins_snap = get_snapshot(&kernel).await?;
    assert!(plugins_snap.root.is_some());
    assert!(started_plugins.elapsed() < Duration::from_secs(2));

    cleanup_db(&db);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn rejected_overrides_are_quarantined_without_losing_healthy_siblings()
-> Result<(), Box<dyn Error>> {
    let db = temp_db_path("wasm-quarantine");
    let wasm = common::build_wasm("plugins/ui-shell")?;
    let kernel = boot_seed_kernel(&db).await?;
    seed_legacy_wasm_record(&kernel, "nacho.ui.shell", &wasm).await?;
    seed_legacy_wasm_record(&kernel, "nacho.ui-registry", &wasm).await?;
    seed_legacy_wasm_record(&kernel, "test.invalid", b"not a component").await?;
    for expected in [2, 0] {
        let (kernel, _) = boot_full_kernel_with_options(Some(&db), false).await?;
        assert!(get_snapshot(&kernel).await?.root.is_some());
        let status: serde_json::Value = kernel
            .call_service(services::KERNEL_CONTROL, "status", Payload::empty())
            .await?
            .parse_json()?;
        assert_eq!(
            status["plugin_recovery"].as_array().unwrap().len(),
            expected
        );
        let persisted: PersistedPluginsRes = kernel
            .call_service(services::KERNEL_CONTROL, "list_persisted", Payload::empty())
            .await?
            .parse_json()?;
        assert_eq!(persisted.plugins.len(), 1);
        assert_eq!(persisted.plugins[0].plugin_id, "nacho.ui.shell");
    }
    cleanup_db(&db);
    Ok(())
}

#[path = "wasm_startup_perf/update_all.rs"]
mod update_all;

#[path = "wasm_startup_perf/staged_providers.rs"]
mod staged_providers;

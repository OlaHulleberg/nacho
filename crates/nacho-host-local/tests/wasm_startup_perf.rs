#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::error::Error;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use nacho_contracts::protocol::{PersistedPluginsRes, PluginRevertReq};
use nacho_contracts::services;
use nacho_contracts::storage::{KvListReq, KvListRes, KvPutReq};
use nacho_contracts::ui::UiSnapshot;
use nacho_host_local::boot_full_kernel_with_options;
use nacho_kernel::{Kernel, Payload};
use serde_json::json;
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn persisted_wasm_meta_backfills_lazily_and_stays_in_sync() -> Result<(), Box<dyn Error>> {
    let db = temp_db_path("meta-backfill");
    let fake_bytes = vec![0x61_u8; 64 * 1024];
    {
        let (kernel, _rpc) = boot_full_kernel_with_options(Some(&db), true).await?;
        seed_legacy_wasm_record(&kernel, "test.legacy-a", &fake_bytes).await?;
        seed_legacy_wasm_record(&kernel, "test.legacy-b", &fake_bytes).await?;
    }

    let (kernel, _rpc) = boot_full_kernel_with_options(Some(&db), true).await?;
    let first: PersistedPluginsRes = kernel
        .call_service(services::KERNEL_CONTROL, "list_persisted", Payload::empty())
        .await?
        .parse_json()?;
    assert_eq!(first.plugins.len(), 2);

    let meta_req = Payload::json(&KvListReq {
        namespace: "kernel_wasm_meta".to_owned(),
        prefix: String::new(),
    })?;
    let meta_res: KvListRes = kernel
        .call_service(services::STORAGE, "kv_list", meta_req)
        .await?
        .parse_json()?;
    assert_eq!(meta_res.entries.len(), 2);

    let started = Instant::now();
    let cached: PersistedPluginsRes = kernel
        .call_service(services::KERNEL_CONTROL, "list_persisted", Payload::empty())
        .await?
        .parse_json()?;
    assert_eq!(cached.plugins.len(), 2);
    assert!(started.elapsed() < Duration::from_millis(5));

    let revert = Payload::json(&PluginRevertReq {
        plugin_id: "test.legacy-a".to_owned(),
    })?;
    kernel
        .call_service(services::KERNEL_CONTROL, "revert_plugin", revert)
        .await?;
    let after: PersistedPluginsRes = kernel
        .call_service(services::KERNEL_CONTROL, "list_persisted", Payload::empty())
        .await?
        .parse_json()?;
    assert_eq!(after.plugins.len(), 1);
    assert_eq!(after.plugins[0].plugin_id, "test.legacy-b");

    cleanup_db(&db);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reentrant_ui_wasm_plugins_boot_and_render_without_deadlock() -> Result<(), Box<dyn Error>> {
    let shell_wasm = common::build_wasm_plugin("plugins/ui-shell", "nacho_ui_shell", "ui-shell")?;
    let sidebar_wasm =
        common::build_wasm_plugin("plugins/ui-sidebar", "nacho_ui_sidebar", "ui-sidebar")?;
    let repos_wasm =
        common::build_wasm_plugin("plugins/plugin-repos", "nacho_plugin_repos", "plugin-repos")?;

    let db = temp_db_path("reentrant-ui-wasm");
    {
        let (seed_kernel, _rpc) = boot_full_kernel_with_options(Some(&db), true).await?;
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
    let wasm = common::build_wasm_plugin("plugins/ui-shell", "nacho_ui_shell", "ui-shell")?;
    let (kernel, _) = boot_full_kernel_with_options(Some(&db), true).await?;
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

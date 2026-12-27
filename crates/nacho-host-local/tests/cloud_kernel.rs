#![cfg(feature = "mobile")]

use nacho_contracts::managed_updates::{ManagedUpdateOutcome, ManagedUpdateRes};
use nacho_contracts::services;
use nacho_host_local::boot_cloud_kernel;
use nacho_kernel::{Payload, PluginState};
use serde_json::json;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cloud_kernel_activates_every_plugin_without_desktop_services()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!("cloud-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let db = dir.join("host.sqlite");
    let (kernel, _rpc) = boot_cloud_kernel(&db, &dir.join("files"), &dir.join("cache")).await?;
    assert!(db.is_file());
    assert_mobile_services(kernel.status());
    assert!(!kernel.has_plugin("nacho.runtime.local"));
    assert!(!kernel.has_plugin("nacho.host.workspace-local"));
    let response = kernel
        .call_service(
            "service.update_provider.worker",
            "check",
            Payload::json(&json!({"id":"worker","background":true}))?,
        )
        .await?;
    let check: ManagedUpdateRes = response.parse_json()?;
    assert!(check.ok);
    assert_eq!(check.outcome, ManagedUpdateOutcome::Skipped);
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

fn assert_mobile_services(status: nacho_kernel::KernelStatus) {
    for plugin in &status.plugins {
        assert_eq!(plugin.state, PluginState::Active, "{plugin:?}");
        for required in &plugin.requires {
            assert!(status.active_services.contains(required), "{plugin:?}");
        }
    }
    for service in [
        services::STORAGE,
        services::HTTP,
        services::TIMER,
        services::ENV,
        services::KERNEL_CONTROL,
        services::EXEC,
        services::FILE_STORE,
        services::RPC,
        services::UI,
        services::RUNTIMES,
        "service.runtime.cloudflare",
        services::PLUGIN_REPOS,
        "service.ui.app_updater",
        services::ACP_REMOTE,
        services::LOOP,
    ] {
        assert!(
            status.active_services.iter().any(|s| s == service),
            "{service}"
        );
    }
    for service in [
        services::FS_LOCAL,
        services::SHELL_LOCAL,
        services::GIT_LOCAL,
        services::BROWSER_AUTH,
        services::APP_UPDATE,
        services::SANDBOXES,
        services::VOICE,
        "service.runtime.local",
    ] {
        assert!(
            !status.active_services.iter().any(|s| s == service),
            "{service}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn saved_mobile_profile_renders_before_account_watch_connects()
-> Result<(), Box<dyn std::error::Error>> {
    use nacho_contracts::ui::{UiClientContext, UiFormFactor, UiInput, UiViewport};
    use nacho_host_local::{BootGate, boot_cloud_kernel_with_options, client::UiTransport};
    use std::{sync::Arc, time::Duration};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    let dir = std::env::temp_dir().join(format!("paired-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let db = dir.join("host.sqlite");
    drop(nacho_host_local::SqliteStoragePlugin::open(&db)?);
    let token = format!("ndev_{}", "a".repeat(64));
    let config = json!({"account":"local","worker_url":url,"deployment_id":"test","device_id":"dev_phone","api_token":token});
    rusqlite::Connection::open(&db)?.execute(
        "INSERT INTO kv VALUES('runtime_cf','config',?1)",
        [config.to_string()],
    )?;
    let gate = Arc::new(BootGate::closed());
    let (kernel, _rpc) = boot_cloud_kernel_with_options(
        &db,
        &dir.join("files"),
        &dir.join("cache"),
        None,
        gate.clone(),
    )
    .await?;
    assert_mobile_services(kernel.status());
    let identity: serde_json::Value = kernel
        .call_service(
            "service.runtime.cloudflare",
            "device_identity",
            Payload::json(&json!({"api_token":token}))?,
        )
        .await?
        .parse_json()?;
    assert_eq!(identity["device_id"], "dev_phone");
    assert_eq!(identity["enrolled"], true);
    let transport = UiTransport::InProcess {
        kernel: kernel.clone(),
    };
    let client = UiClientContext {
        os: "android".into(),
        form_factor: UiFormFactor::Mobile,
        input: UiInput::Touch,
        viewport: UiViewport::Compact,
    };
    let snapshot = transport.get_ui_snapshot_with_context(&client).await?;
    assert!(snapshot.root.is_some());
    assert!(!serde_json::to_string(&snapshot)?.contains("nacho.ui-onboarding.startup"));
    assert!(
        tokio::time::timeout(Duration::from_millis(150), listener.accept())
            .await
            .is_err()
    );
    gate.open();
    let _ = tokio::time::timeout(Duration::from_secs(3), listener.accept()).await??;
    for plugin in kernel.status().plugins {
        let _ = kernel.unload(&plugin.id).await;
    }
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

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

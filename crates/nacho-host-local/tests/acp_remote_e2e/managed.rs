use super::*;
use nacho_contracts::timer::CancelOwnerTimersReq;

const APP: &str = "service.ui.app_updater";
const HARNESSES: &str = "service.update_provider.harnesses";
const WORKER: &str = "service.update_provider.worker";
const PROXY: &str = "service.update_provider.acp_proxy";

async fn cancel_background_timers(kernel: &Kernel) -> Result<(), Box<dyn Error>> {
    for owner in ["nacho.app-updater", "nacho.acp-remote", "nacho.github"] {
        let request = CancelOwnerTimersReq {
            owner_plugin_id: owner.to_owned(),
        };
        let _: Value = call_json(kernel, services::TIMER, "cancel_owner", &request).await?;
    }
    kernel.drain_events().await;
    Ok(())
}

async fn settings(kernel: &Kernel) -> Result<String, Box<dyn Error>> {
    let snapshot: Value = call_json(kernel, services::UI, "get_snapshot", &json!({})).await?;
    Ok(snapshot["root"].to_string())
}

async fn action(kernel: &Kernel, method: &str) -> Result<Value, Box<dyn Error>> {
    let req = json!({
        "surface_id":"nacho.app-updater.settings", "plugin_id":"nacho.app-updater",
        "service":APP, "action_id":method, "payload":{"provider":HARNESSES,"id":"pr4-cli"}
    });
    call_json(kernel, services::UI, "dispatch_action", &req).await
}

async fn open_settings(kernel: &Kernel) -> Result<(), Box<dyn Error>> {
    kv_put(
        kernel,
        "runtime_cf",
        "config",
        json!({
            "account":"test", "worker_url":"http://127.0.0.1:1", "worker_api":6,
            "device_id":"dev_test", "api_token":"ndev_test"
        }),
    )
    .await?;
    kv_put(kernel, "acp_host_boat", "config", json!({"api_key":"test"})).await?;
    let req = json!({
        "surface_id":"settings", "plugin_id":"nacho.ui.conversation", "service":"service.ui.conversation",
        "action_id":"set_settings_tab", "payload":{"tab":"updates"}
    });
    let response: Value = call_json(kernel, services::UI, "dispatch_action", &req).await?;
    assert_eq!(response["data"]["settings_tab"], "updates");
    Ok(())
}

#[tokio::test]
async fn settings_shows_active_managed_components_read_only_and_updates_cli_automatically()
-> Result<(), Box<dyn Error>> {
    let (addr, checks, updates) = spawn_pr4_version_server("1.5.0").await?;
    let (kernel, _) = boot_full_kernel(None).await?;
    cancel_background_timers(&kernel).await?;
    seed_pr4_acp_and_updater(&kernel, &format!("http://{addr}")).await?;
    open_settings(&kernel).await?;
    let initial = settings(&kernel).await?;
    assert!(initial.contains("Runtime & tools"));
    assert!(initial.contains("PR4 CLI"));
    for name in [
        "Managed components",
        "Cloudflare Worker",
        "ACP proxy",
        WORKER,
        HARNESSES,
        PROXY,
        "managed_apply",
        "managed_check",
        "app-updater-auto-component:",
    ] {
        assert!(!initial.contains(name), "unexpected managed UI {name}");
    }
    let _: Value = call_json(
        &kernel,
        services::ACP_REMOTE,
        "check_versions",
        &json!({"force": true}),
    )
    .await?;
    let updated: Value = call_json(
        &kernel,
        APP,
        "update_components",
        &json!({"count": 1, "owner": "nacho.acp-remote"}),
    )
    .await?;
    assert!(updated.is_string(), "{updated}");
    assert!(checks.load(Ordering::SeqCst) > 0);
    assert_eq!(updates.load(Ordering::SeqCst), 1);
    let updated_settings = settings(&kernel).await?;
    assert!(!updated_settings.contains("Runtime & tools"));
    assert!(!updated_settings.contains("Managed components"));
    assert!(!updated_settings.contains("managed-apply"));
    assert!(!updated_settings.contains("managed_check"));
    let unsupported = action(&kernel, "managed_apply").await?;
    assert_eq!(unsupported["ok"], false);
    Ok(())
}

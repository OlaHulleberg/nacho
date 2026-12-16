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
async fn settings_discovers_companions_and_routes_cli_updates() -> Result<(), Box<dyn Error>> {
    let (addr, checks, updates) = spawn_pr4_version_server("1.5.0").await?;
    let (kernel, _) = boot_full_kernel(None).await?;
    cancel_background_timers(&kernel).await?;
    seed_pr4_acp_and_updater(&kernel, &format!("http://{addr}")).await?;
    open_settings(&kernel).await?;
    let initial = settings(&kernel).await?;
    for name in [
        "Managed components",
        "PR4 CLI",
        "Cloudflare Worker",
        "ACP proxy",
        WORKER,
        HARNESSES,
        PROXY,
    ] {
        assert!(initial.contains(name), "missing {name}");
    }
    let checked = action(&kernel, "managed_check").await?;
    assert_eq!(checked["ok"], true, "{checked}");
    assert!(checks.load(Ordering::SeqCst) > 0);
    let offered = settings(&kernel).await?;
    assert!(offered.contains(&format!("managed-apply-{HARNESSES}-pr4-cli")));
    let applied = action(&kernel, "managed_apply").await?;
    assert_eq!(applied["ok"], true, "{applied}");
    assert_eq!(updates.load(Ordering::SeqCst), 1);
    assert!(
        !settings(&kernel)
            .await?
            .contains(&format!("managed-apply-{HARNESSES}-pr4-cli"))
    );
    kernel.disable("nacho.acp-host-boat").await?;
    let without_proxy = settings(&kernel).await?;
    assert!(!without_proxy.contains(PROXY));
    assert!(without_proxy.contains(WORKER));
    kernel.enable("nacho.acp-host-boat").await?;
    assert!(settings(&kernel).await?.contains(PROXY));
    kernel.unload("nacho.runtime.cloudflare").await?;
    assert!(!settings(&kernel).await?.contains(WORKER));
    kernel.disable("nacho.acp-remote").await?;
    assert!(!settings(&kernel).await?.contains(HARNESSES));
    assert_eq!(action(&kernel, "managed_apply").await?["ok"], false);
    Ok(())
}

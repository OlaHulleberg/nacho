#[path = "full_app_e2e/mod.rs"]
mod harness;

use std::sync::Arc;
use std::time::Duration;

use harness::boundary::{AppImageEnvSim, create_fake_appimage_mount_dir};
use harness::driver::{AppDriver, HermeticConfig, ObserveView};
use harness::mock_cloud::MockCloudServer;
use harness::wasm_plugins::{
    ACP_HARNESS_CODEX_WASM, ACP_REMOTE_WASM, RUNTIME_CLOUDFLARE_WASM, build_wasm_bundle,
    build_wasm_bytes,
};
use nacho_contracts::services;
use nacho_host_local::default_host_dispatch_policy;
use nacho_kernel::CallClass;
use serde_json::{Value, json};

fn init_test_result(res: Result<(), String>) {
    if let Err(err) = res {
        assert!(err.is_empty(), "{err}");
    }
}

async fn ensure_cloud_acp_ready(driver: &AppDriver) -> Result<(), String> {
    let _ = driver
        .call(services::ACP_REMOTE, "list", json!({ "force": true }))
        .await?;
    driver
        .wait_for(Duration::from_secs(10), "cloud ACP providers ready", || async {
            let ready = driver.ready_providers().await?;
            if ready.iter().any(|id| id == "acp_codex")
                && ready.iter().any(|id| id == "acp_claude")
            {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        })
        .await
}

async fn select_codex(driver: &AppDriver) -> Result<(), String> {
    let _ = driver
        .act(
            "service.ui.conversation",
            "set_model",
            json!({ "provider_id": "acp_codex", "model": "gpt-6-luna" }),
        )
        .await?;
    Ok(())
}

async fn select_codex_and_send(driver: &AppDriver, prompt: &str) -> Result<Value, String> {
    select_codex(driver).await?;
    driver
        .act(
            "service.ui.conversation",
            "send_prompt",
            json!({ "prompt": prompt }),
        )
        .await
}

#[tokio::test]
async fn discovered_speed_reaches_model_config_and_resets_on_switch() -> Result<(), String> {
    let driver = AppDriver::start_hermetic(HermeticConfig::default()).await?;
    driver.complete_cloud_onboarding().await?;
    ensure_cloud_acp_ready(&driver).await?;
    select_codex(&driver).await?;
    let service = "service.ui.conversation";
    let mut request = json!({
        "provider_id": "acp_codex", "model": "gpt-6-luna", "service_tier": "priority"
    });
    for tier in ["priority", "default"] {
        request["service_tier"] = json!(tier);
        let result = driver
            .act(service, "set_service_tier", request.clone())
            .await?;
        assert_eq!(result["ok"], true, "{result}");
        let config = driver
            .call(services::PROVIDERS, "resolve_model", Value::Null)
            .await?;
        assert_eq!(config["config"]["service_tier"], tier);
    }
    let other = json!({"provider_id": "acp_codex", "model": "gpt-6.3-astra"});
    driver.act(service, "set_model", other).await?;
    let config = driver
        .call(services::PROVIDERS, "resolve_model", Value::Null)
        .await?;
    assert!(config["config"]["service_tier"].is_null());
    let stale = driver.act(service, "set_service_tier", request).await?;
    assert_eq!(stale["ok"], false);
    driver.assert_invariants()
}

#[test]
fn dispatch_policy_classifies_cloud_pool_operation_as_long_running() {
    let policy = default_host_dispatch_policy();
    assert_eq!(
        policy.resolve_class("service.runtime.cloudflare", "pool_operation"),
        CallClass::LongRunning
    );
    assert_eq!(
        policy.resolve_class("service.runtime.cloudflare", "sync_now"),
        CallClass::LongRunning
    );
    assert!(
        policy.resolve_timeout("service.runtime.cloudflare", "pool_operation")
            >= Some(Duration::from_secs(120))
    );
}

#[tokio::test]
async fn scenario_1_fresh_wipe_onboarding_concurrent_wasm_mount_and_cloud_turn() {
    let res = run_scenario_1().await;
    init_test_result(res);
}

async fn run_scenario_1() -> Result<(), String> {
    let driver = AppDriver::start_hermetic(HermeticConfig::default()).await?;
    let initial = driver.observe(ObserveView::Onboarding).await?;
    if initial["active"] != true {
        return Err(format!("expected onboarding active on fresh DB: {initial}"));
    }
    driver.complete_cloud_onboarding().await?;
    ensure_cloud_acp_ready(&driver).await?;

    let acp_remote = build_wasm_bundle(&ACP_REMOTE_WASM)?;
    let codex = build_wasm_bundle(&ACP_HARNESS_CODEX_WASM)?;
    if let Some(cloud) = driver.cloud() {
        cloud.set_pool_delay_ms(300);
    }
    let _ = driver.install_batch(&[acp_remote, codex]).await?;

    let ready = driver.ready_providers().await?;
    if !ready.iter().any(|id| id == "acp_codex") || !ready.iter().any(|id| id == "acp_claude") {
        return Err(format!(
            "cloud ACP providers disappeared after concurrent WASM mount: {ready:?}"
        ));
    }
    let picker = driver.observe(ObserveView::ModelPicker).await?;
    let rendered_options = picker["dropdown_options"].as_array().map_or(0, Vec::len);
    if rendered_options == 0 {
        return Err(format!(
            "rendered composer-model-dd dropdown is empty after WASM mount: {picker}"
        ));
    }
    if let Some(on_open) = picker["on_open_action"].as_object() {
        let svc = on_open["service"].as_str().unwrap_or_default();
        let act = on_open["action_id"].as_str().unwrap_or_default();
        let payload = on_open.get("payload").cloned().unwrap_or_else(|| json!({}));
        let open_res = driver.act(svc, act, payload).await?;
        if open_res["ok"] != true {
            return Err(format!("model picker on_open_action failed: {open_res}"));
        }
    }

    let send = select_codex_and_send(&driver, "Hello cloud from scenario 1").await?;
    if send["ok"] != true {
        return Err(format!("send_prompt failed: {send}"));
    }
    let sidebar = driver.observe(ObserveView::Sidebar).await?;
    let threads = sidebar["threads"].as_array().map_or(0, Vec::len);
    if threads == 0 {
        return Err(format!("expected at least 1 thread after send: {sidebar}"));
    }
    let sid = sidebar["threads"][0]["id"]
        .as_str()
        .ok_or_else(|| "missing session id".to_owned())?;
    let events = driver
        .call(services::SESSION, "get_events", json!({ "session_id": sid }))
        .await?;
    let has_reply = events["events"].as_array().is_some_and(|list| {
        list.iter()
            .any(|ev| ev["kind"].as_str() == Some("assistant_message"))
    });
    if !has_reply {
        return Err(format!("expected assistant_message event: {events}"));
    }
    driver.assert_invariants()
}

#[tokio::test]
async fn scenario_2_wasm_plugin_hotswap_under_active_cloud_turn() {
    let res = run_scenario_2().await;
    init_test_result(res);
}

async fn disable_thread_titles(driver: &AppDriver) -> Result<(), String> {
    let disabled = driver
        .act("service.ui.thread_titles", "set_mode", json!("off"))
        .await?;
    if disabled["ok"] != true {
        return Err(format!("failed to disable thread titles: {disabled}"));
    }
    Ok(())
}

async fn run_scenario_2() -> Result<(), String> {
    let driver = AppDriver::start_hermetic(HermeticConfig::default()).await?;
    driver.complete_cloud_onboarding().await?;
    ensure_cloud_acp_ready(&driver).await?;
    disable_thread_titles(&driver).await?;

    let acp_remote_bytes = build_wasm_bytes(&ACP_REMOTE_WASM)?;
    let codex_bytes = build_wasm_bytes(&ACP_HARNESS_CODEX_WASM)?;
    select_codex(&driver).await?;
    let (ready, resume) = driver.cloud().ok_or("missing mock cloud")?.hold_next_turn();

    let kernel_clone = driver.kernel.clone();
    let turn_handle = tokio::spawn(async move {
        let req = nacho_contracts::ui::UiActionReq {
            surface_id: "driver".to_owned(),
            plugin_id: String::new(),
            service: "service.ui.conversation".to_owned(),
            action_id: "send_prompt".to_owned(),
            payload: json!({ "prompt": "Stream while plugins hot-swap" }),
        };
        let payload = nacho_kernel::Payload::json(&req).map_err(|e| e.to_string())?;
        let out = kernel_clone
            .call_service(services::UI, "dispatch_action", payload)
            .await
            .map_err(|e| e.to_string())?;
        out.parse_json::<Value>().map_err(|e| e.to_string())
    });

    tokio::time::timeout(Duration::from_secs(5), ready)
        .await
        .map_err(|_| "cloud turn never started")?
        .map_err(|_| "cloud stream closed before reload")?;
    let status = driver
        .call(services::KERNEL_CONTROL, "status", json!({}))
        .await?;
    if status["active_work_count"] != 0 || status["is_idle"] != true {
        return Err(format!(
            "active cloud turn must not count as local active work: {status}"
        ));
    }
    let _ = driver
        .reload_wasm(&ACP_REMOTE_WASM, &acp_remote_bytes)
        .await?;
    let _ = driver
        .reload_wasm(&ACP_HARNESS_CODEX_WASM, &codex_bytes)
        .await?;

    resume.send(()).map_err(|_| "cloud stream closed during reload")?;
    let turn_res = turn_handle
        .await
        .map_err(|e| format!("join turn task: {e}"))??;
    if turn_res["ok"] != true {
        return Err(format!("turn failed during hotswap: {turn_res}"));
    }
    let ready = driver.ready_providers().await?;
    if !ready.iter().any(|id| id == "acp_codex") {
        return Err(format!("acp_codex missing after mid-turn hotswap: {ready:?}"));
    }
    driver.assert_invariants()
}

#[tokio::test]
async fn scenario_3_resync_and_full_host_restart_recovery() {
    let res = run_scenario_3().await;
    init_test_result(res);
}

async fn run_scenario_3() -> Result<(), String> {
    let mut driver = AppDriver::start_hermetic(HermeticConfig::default()).await?;
    driver.complete_cloud_onboarding().await?;
    ensure_cloud_acp_ready(&driver).await?;

    let acp_remote_bytes = build_wasm_bytes(&ACP_REMOTE_WASM)?;
    let _ = driver
        .reload_wasm(&ACP_REMOTE_WASM, &acp_remote_bytes)
        .await?;

    let send = select_codex_and_send(&driver, "Persist me across restart").await?;
    if send["ok"] != true {
        return Err(format!("send_prompt failed before restart: {send}"));
    }
    let _ = driver
        .call("service.runtime.cloudflare", "sync_now", json!({}))
        .await?;

    driver.restart().await?;

    let summary = driver.observe(ObserveView::Summary).await?;
    if summary["default_runtime"].as_str() != Some("cloudflare") {
        return Err(format!("expected cloudflare default after restart: {summary}"));
    }
    let ready = driver.ready_providers().await?;
    if !ready.iter().any(|id| id == "acp_codex") || !ready.iter().any(|id| id == "acp_claude") {
        return Err(format!("ACP providers missing immediately after restart: {ready:?}"));
    }
    let sidebar = driver.observe(ObserveView::Sidebar).await?;
    if sidebar["threads"].as_array().map_or(0, Vec::len) == 0 {
        return Err(format!("persisted thread lost after restart: {sidebar}"));
    }
    driver.assert_invariants()
}

#[tokio::test]
async fn scenario_4_multi_device_realtime_sync_and_live_turn_watching() {
    let res = run_scenario_4().await;
    init_test_result(res);
}

async fn run_scenario_4() -> Result<(), String> {
    let cloud = Arc::new(MockCloudServer::start().await?);
    cloud.set_turn_chunk_delay_ms(80);
    let dev_a = AppDriver::start_hermetic(HermeticConfig {
        cloud: Some(Arc::clone(&cloud)),
        ..Default::default()
    })
    .await?;
    let dev_b = AppDriver::start_hermetic(HermeticConfig {
        cloud: Some(Arc::clone(&cloud)),
        ..Default::default()
    })
    .await?;

    dev_a.complete_cloud_onboarding().await?;
    ensure_cloud_acp_ready(&dev_a).await?;
    dev_b.complete_cloud_onboarding().await?;

    send_and_wait_for_generated_title(&dev_a).await?;
    let _ = dev_a
        .call("service.runtime.cloudflare", "sync_now", json!({}))
        .await?;

    let synced_sid = wait_for_synced_thread(&dev_b).await?;
    let select = dev_b
        .act(
            "service.ui.shell",
            "select_session",
            json!({ "session_id": synced_sid }),
        )
        .await?;
    if select["ok"] != true {
        return Err(format!("Device B select_session failed: {select}"));
    }
    let _ = dev_b
        .call("service.runtime.cloudflare", "sync_now", json!({}))
        .await?;
    wait_for_assistant_event(&dev_b, &synced_sid).await?;
    verify_replayed_title(&dev_b, &cloud).await?;
    dev_a.assert_invariants()?;
    dev_b.assert_invariants()
}

async fn verify_replayed_title(driver: &AppDriver, cloud: &MockCloudServer) -> Result<(), String> {
    let activity = driver
        .call(services::THREAD_TITLES, "activity", json!({}))
        .await?;
    let completions = cloud.completions();
    if completions != 1 || activity["sessions"] != json!({}) {
        return Err(format!(
            "Expected one writer completion and no replay activity, got {completions} and {activity}"
        ));
    }
    Ok(())
}

async fn send_and_wait_for_generated_title(driver: &AppDriver) -> Result<(), String> {
    let send = select_codex_and_send(driver, "Hello from Device A").await?;
    if send["ok"] != true {
        return Err(format!("Device A send_prompt failed: {send}"));
    }
    driver
        .wait_for(
            Duration::from_secs(10),
            "writer generates a thread title",
            || async {
                let result = driver
                    .call(services::SESSION, "list_sessions", json!({}))
                    .await?;
                let session = &result["sessions"][0];
                Ok((session["title_source"] == "auto"
                    && session["title"] == "Mock Cloud Thread Title")
                    .then_some(()))
            },
        )
        .await
}

async fn wait_for_synced_thread(driver: &AppDriver) -> Result<String, String> {
    driver
        .wait_for(
            Duration::from_secs(10),
            "Device B receives thread via WS sync",
            || async {
                let sidebar = driver.observe(ObserveView::Sidebar).await?;
                let first = sidebar["threads"]
                    .as_array()
                    .and_then(|arr| arr.first())
                    .and_then(|t| t["id"].as_str())
                    .map(str::to_owned);
                Ok(first)
            },
        )
        .await
}

async fn wait_for_assistant_event(driver: &AppDriver, sid: &str) -> Result<(), String> {
    driver
        .wait_for(
            Duration::from_secs(8),
            "Device B replays assistant message",
            || async {
                let events = driver
                    .call(services::SESSION, "get_events", json!({ "session_id": sid }))
                    .await?;
                let ok = events["events"].as_array().is_some_and(|list| {
                    list.iter()
                        .any(|ev| ev["kind"].as_str() == Some("assistant_message"))
                });
                Ok(ok.then_some(()))
            },
        )
        .await
}

#[tokio::test]
async fn scenario_5_appimage_mount_cwd_never_uploads_mount_files() {
    let res = run_scenario_5().await;
    init_test_result(res);
}

async fn run_scenario_5() -> Result<(), String> {
    let mount_root = std::env::temp_dir().join(format!(".mount_NachoE2E_{}", std::process::id()));
    let mount_usr = create_fake_appimage_mount_dir(&mount_root)?;
    let sim = AppImageEnvSim {
        cwd: Some(mount_usr),
        owd: None,
        appimage: Some("/opt/Nacho.AppImage".to_owned()),
        appdir: Some(mount_root.clone()),
    };
    let result = async {
        let driver = AppDriver::start_hermetic(HermeticConfig {
            appimage_env: sim,
            ..Default::default()
        })
        .await?;
        let env_res = driver
            .call(services::ENV, "detect_providers", Value::Null)
            .await?;
        if !env_res["cwd"].is_null() {
            return Err(format!("expected cwd=null inside AppImage mount, got: {env_res}"));
        }
        driver.complete_cloud_onboarding().await?;
        ensure_cloud_acp_ready(&driver).await?;
        let send = select_codex_and_send(&driver, "No workspace cloud turn").await?;
        if send["ok"] != true {
            return Err(format!("AppImage turn failed: {send}"));
        }
        if let Some(cloud) = driver.cloud()
            && !cloud.workspace_uploads().is_empty()
        {
            return Err(format!(
                "expected zero workspace uploads in No workspace mode, got: {:?}",
                cloud.workspace_uploads()
            ));
        }
        driver.assert_invariants()
    }
    .await;
    let _ = std::fs::remove_dir_all(&mount_root);
    result
}

#[tokio::test]
async fn scenario_6_wasm_slow_pool_operation_runs_concurrently_without_blocking() {
    let res = run_scenario_6().await;
    init_test_result(res);
}

async fn run_scenario_6() -> Result<(), String> {
    let driver = AppDriver::start_hermetic(HermeticConfig::default()).await?;
    driver.complete_cloud_onboarding().await?;
    ensure_cloud_acp_ready(&driver).await?;

    let cf_bytes = build_wasm_bytes(&RUNTIME_CLOUDFLARE_WASM)?;
    let _ = driver
        .reload_wasm(&RUNTIME_CLOUDFLARE_WASM, &cf_bytes)
        .await?;
    if let Some(cloud) = driver.cloud() {
        cloud.set_pool_delay_ms(500);
    }

    let kernel_clone = driver.kernel.clone();
    let slow_pool = tokio::spawn(async move {
        let req = nacho_kernel::Payload::json(&json!({
            "service": services::ACP_REMOTE,
            "method": "list_models_batch",
            "input": { "harnesses": [] }
        }))
        .map_err(|e| e.to_string())?;
        let out = kernel_clone
            .call_service("service.runtime.cloudflare", "pool_operation", req)
            .await
            .map_err(|e| e.to_string())?;
        out.parse_json::<Value>().map_err(|e| e.to_string())
    });

    tokio::time::sleep(Duration::from_millis(60)).await;
    let start = std::time::Instant::now();
    let snap = driver.observe(ObserveView::Summary).await?;
    let ui_elapsed = start.elapsed();
    if ui_elapsed >= Duration::from_millis(400) {
        return Err(format!(
            "UI snapshot blocked behind slow WASM pool_operation ({ui_elapsed:?}): {snap}"
        ));
    }
    let pool_res = slow_pool
        .await
        .map_err(|e| format!("join slow pool task: {e}"))??;
    if !pool_res["items"].is_array() {
        return Err(format!("unexpected pool_operation response: {pool_res}"));
    }
    driver.assert_invariants()
}

#[tokio::test]
async fn selected_remote_thread_waits_for_only_the_root_tail() -> Result<(), String> {
    let cloud = Arc::new(MockCloudServer::start().await?);
    let driver = AppDriver::start_hermetic(HermeticConfig {
        cloud: Some(cloud.clone()),
        ..Default::default()
    })
    .await?;
    driver.complete_cloud_onboarding().await?;
    let (release, gate) = tokio::sync::oneshot::channel();
    {
        let mut state = cloud.state.lock().unwrap_or_else(|e| e.into_inner());
        for n in 1..=350 {
            state.turns.append_event(
                "long",
                "user_message",
                json!({"content":format!("remote-turn-{n}")}),
            );
        }
        state
            .account
            .upsert_thread_from_turn("long", "Long thread", 350);
        state.account.upsert_thread_from_turn("child", "Child", 1);
        let child = state
            .account
            .threads
            .get_mut("child")
            .ok_or("missing child")?;
        child["kind"] = json!("subagent");
        child["parent_session_id"] = json!("long");
        state.event_gate = Some(gate);
    }
    driver
        .call("service.runtime.cloudflare", "sync_now", json!({}))
        .await?;
    driver
        .act(
            "service.ui.shell",
            "select_session",
            json!({"session_id":"long"}),
        )
        .await?;
    let render = || driver.call("service.ui.conversation", "render_ui", json!({}));
    let tree = render().await?.to_string();
    assert!(tree.contains("conversation-loading") && tree.contains("Long thread"));
    assert!(!tree.contains("send_prompt") && !tree.contains("New Thread"));
    let _ = release.send(());
    driver
        .wait_for(Duration::from_secs(10), "latest transcript", || async {
            let tree = render().await?.to_string();
            Ok(tree.contains("remote-turn-350").then_some(()))
        })
        .await?;
    let state = cloud.state.lock().unwrap_or_else(|e| e.into_inner());
    let requests = state
        .requests
        .iter()
        .filter(|s| s.contains("/events?"))
        .collect::<Vec<_>>();
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert!(requests[0].contains("before_seq=") && !requests[0].contains("child="));
    Ok(())
}

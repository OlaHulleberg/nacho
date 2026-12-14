#[path = "managed.rs"]
mod managed;

use super::*;
use axum::Router;
use axum::routing::get;
use nacho_contracts::storage::{KvGetReq, KvGetRes};
use nacho_contracts::timer::CancelOwnerTimersReq;
use nacho_contracts::ui::{UiActionReq, UiActionRes};
use nacho_host_local::dispatch_ui_action;
use serde_json::Value;
use tokio::net::TcpListener;

const REPOS: &str = "nacho.plugin-repos";
const SHELL: &str = "nacho.ui.shell";

async fn store(kernel: &Kernel, key: &str, value: Value) -> Result<(), Box<dyn Error>> {
    let input = Payload::json(&KvPutReq {
        namespace: "plugin_repos".to_owned(),
        key: key.to_owned(),
        value,
    })?;
    kernel
        .call_service(services::STORAGE, "kv_put", input)
        .await?;
    Ok(())
}

async fn receipt(kernel: &Kernel) -> Result<Value, Box<dyn Error>> {
    let req = Payload::json(&KvGetReq {
        namespace: "plugin_repos".to_owned(),
        key: "installed".to_owned(),
    })?;
    let res: KvGetRes = kernel
        .call_service(services::STORAGE, "kv_get", req)
        .await?
        .parse_json()?;
    res.value.ok_or_else(|| "missing receipt".into())
}

async fn seed_catalog(
    kernel: &Kernel,
    origin: &str,
    plugins: [(&str, &[u8]); 2],
) -> Result<Value, Box<dyn Error>> {
    let mut installed = json!({});
    let mut entries = Vec::new();
    for (id, bytes) in plugins {
        seed_legacy_wasm_record(kernel, id, bytes).await?;
        let manifest = kernel
            .status()
            .plugins
            .into_iter()
            .find(|p| p.id == id)
            .unwrap();
        entries.push(json!({
            "id":id, "name":id, "version":manifest.version, "provides":manifest.provides,
            "requires":manifest.requires, "sha256":sha256_hex(bytes), "size_bytes":bytes.len(),
            "wasm_url":format!("{origin}/{id}")
        }));
        installed[id] = json!({
            "plugin_id":id,"version":"0.0.1","sha256":"0".repeat(64),"repo_id":"nacho-official"
        });
    }
    store(kernel, "installed", installed).await?;
    store(
        kernel,
        "sources",
        json!([{
            "id":"nacho-official",
            "name":"Local",
            "owner":"Local",
            "url":origin,
            "public_key":"",
            "enabled":true
        }]),
    )
    .await?;
    set_auto_update(kernel, false).await?;
    Ok(json!({
        "format_version":1, "generated_at":"123", "signature":"", "plugins":entries,
        "repo":{"name":"Local","url":origin,"public_key":""}
    }))
}

async fn update(kernel: &Kernel, index: Value) -> Result<UiActionRes, Box<dyn Error>> {
    store(kernel, "idx:nacho-official", index).await?;
    let req = UiActionReq {
        surface_id: "plugins".to_owned(),
        plugin_id: REPOS.to_owned(),
        service: services::PLUGIN_REPOS.to_owned(),
        action_id: "update_all".to_owned(),
        payload: Value::Null,
    };
    let result = dispatch_ui_action(kernel, &req).await?.parse_json()?;
    assert!(get_snapshot(kernel).await?.root.is_some());
    Ok(result)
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

async fn cancel_background_update_timers(kernel: &Kernel) -> Result<(), Box<dyn Error>> {
    for owner in ["nacho.app-updater", "nacho.acp-remote"] {
        let req = Payload::json(&CancelOwnerTimersReq {
            owner_plugin_id: owner.to_owned(),
        })?;
        let _ = kernel.call_service(services::TIMER, "cancel_owner", req).await;
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wasm_updater_commits_itself_and_shell_only_after_validation() -> Result<(), Box<dyn Error>>
{
    let db = temp_db_path("update-all");
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http:{0}{0}{1}", "/", listener.local_addr()?);
    let shell = common::build_wasm_plugin("plugins/ui-shell", "nacho_ui_shell", "ui-shell")?;
    let repos =
        common::build_wasm_plugin("plugins/plugin-repos", "nacho_plugin_repos", "plugin-repos")?;
    let (seed, _) = boot_full_kernel_with_options(Some(&db), true).await?;
    cancel_background_update_timers(&seed).await?;
    let index = seed_catalog(&seed, &origin, [(SHELL, &shell), (REPOS, &repos)]).await?;
    let app = Router::new()
        .route(&format!("/{REPOS}"), get(move || async move { repos }))
        .route(&format!("/{SHELL}"), get(move || async move { shell }));
    let server = tokio::spawn(async move { axum::serve(listener, app).await });
    let (kernel, _) = boot_full_kernel_with_options(Some(&db), false).await?;
    cancel_background_update_timers(&kernel).await?;
    set_auto_update(&kernel, true).await?;
    let probe = std::sync::Arc::new(managed::Probe::default());
    kernel
        .register_plugin(probe.clone(), Payload::empty())
        .await?;
    let original = receipt(&kernel).await?;
    let mut wrong = index.clone();
    wrong["plugins"][1]["version"] = json!("99.0.0");
    let failed = update(&kernel, wrong).await?;
    assert!(!failed.ok, "{failed:?}");
    assert_eq!(receipt(&kernel).await?, original);
    assert!(probe.calls.lock().unwrap().is_empty());
    let response = update(&kernel, index.clone()).await?;
    assert!(response.ok, "{response:?}");
    probe.verify(response.message.as_deref().unwrap());
    assert_eq!(response.data["update_summary"], response.message.unwrap());
    server.abort();
    set_auto_update(&kernel, false).await?;
    let (restored, _) = boot_full_kernel_with_options(Some(&db), false).await?;
    cancel_background_update_timers(&restored).await?;
    assert!(get_snapshot(&restored).await?.root.is_some());
    let saved = receipt(&restored).await?;
    for (i, id) in [SHELL, REPOS].into_iter().enumerate() {
        assert_eq!(saved[id]["sha256"], index["plugins"][i]["sha256"]);
    }
    cleanup_db(&db);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reloading_native_and_wasm_repositories_preserves_active_operations()
-> Result<(), Box<dyn Error>> {
    let db = temp_db_path("reload-operations");
    let (kernel, _) = boot_full_kernel_with_options(Some(&db), true).await?;
    let active = [
        ("updating_plugins", json!([REPOS])),
        ("syncing", json!(["repo"])),
        ("add_error", json!("retry")),
        (
            "update_notice",
            json!({"message":"pending","running":true,"warning":false}),
        ),
    ];
    for (key, value) in &active {
        store(&kernel, key, value.clone()).await?;
    }
    kernel.disable(REPOS).await?;
    kernel.enable(REPOS).await?;
    let native = std::sync::Arc::new(nacho_plugin_repos::PluginReposNativePlugin::new());
    let bytes =
        common::build_wasm_plugin("plugins/plugin-repos", "nacho_plugin_repos", "plugin-repos")?;
    let wasm = kernel.load_instance_bytes(&bytes)?;
    for candidate in [
        native as std::sync::Arc<dyn nacho_kernel::PluginInstance>,
        wasm,
    ] {
        kernel.reload_plugin(REPOS, candidate, None).await?;
        for (key, value) in &active {
            let input = Payload::json(&KvGetReq {
                namespace: "plugin_repos".into(),
                key: (*key).into(),
            })?;
            let res: KvGetRes = kernel
                .call_service(services::STORAGE, "kv_get", input)
                .await?
                .parse_json()?;
            assert_eq!(res.value.as_ref(), Some(value), "{key}");
        }
    }
    let (restarted, _) = boot_full_kernel_with_options(Some(&db), true).await?;
    let notice: Value = restarted
        .call_service(services::PLUGIN_REPOS, "get_update_notice", Payload::empty())
        .await?
        .parse_json()?;
    assert!(notice.is_null());
    cleanup_db(&db);
    Ok(())
}

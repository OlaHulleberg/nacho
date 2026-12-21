use super::*;
use nacho_contracts::protocol::{PluginArtifact, PluginBatchReq};
use nacho_contracts::storage::LogReadRes;
use nacho_kernel::{KernelError, PluginState};
use serde_json::Value;

const HOST: &str = "nacho.acp-host-boat";
const RUNTIME: &str = "nacho.runtime.cloudflare";
const INVALID: &str = "test.spin-service";

fn artifact(id: &str, version: String, bytes: Vec<u8>) -> PluginArtifact {
    PluginArtifact {
        plugin_id: id.into(),
        version,
        min_contracts_version: String::new(),
        sha256: sha256_hex(&bytes),
        wasm_base64: STANDARD.encode(bytes),
    }
}

fn providers(kernel: &Kernel) -> Result<Vec<PluginArtifact>, Box<dyn Error>> {
    let plugins = kernel.status().plugins;
    let mut artifacts = Vec::new();
    for (id, directory, name) in [
        (HOST, "plugins/acp-host-boat", "nacho_acp_host_boat"),
        (
            RUNTIME,
            "plugins/runtime-cloudflare",
            "nacho_runtime_cloudflare",
        ),
    ] {
        let plugin = plugins.iter().find(|p| p.id == id).unwrap();
        let bytes = common::build_wasm_plugin(directory, name, "providers")?;
        artifacts.push(artifact(id, plugin.version.clone(), bytes));
    }
    Ok(artifacts)
}

async fn setup(kernel: &Kernel) -> Result<PluginArtifact, Box<dyn Error>> {
    for (namespace, key, value) in [
        ("acp_host_boat", "config", json!({"api_key":"fixture"})),
        ("runtimes", "separate_local_acp", json!(true)),
    ] {
        let input = Payload::json(&json!({"namespace":namespace,"key":key,"value":value}))?;
        kernel
            .call_service(services::STORAGE, "kv_put", input)
            .await?;
    }
    let slot = Payload::json(&json!({
        "id":INVALID, "plugin_id":INVALID, "service":"fixture.spin", "slot":"sidebar_footer"
    }))?;
    kernel
        .call_service("service.ui.shell", "register_slot_provider", slot)
        .await?;
    let bytes = common::build_wasm_plugin(
        "crates/nacho-host-local/tests/fixtures/spin-service",
        "nacho_test_spin_service",
        "spin-service",
    )?;
    Ok(artifact(INVALID, "0.1.0".into(), bytes))
}

async fn deployment_log(kernel: &Kernel) -> Result<LogReadRes, KernelError> {
    let input = Payload::json(&json!({"stream":"boat:deployment"}))?;
    kernel
        .call_service(services::STORAGE, "log_read", input)
        .await?
        .parse_json()
}

async fn install(kernel: &Kernel, plugins: Vec<PluginArtifact>) -> Result<Value, KernelError> {
    let input = Payload::json(&PluginBatchReq {
        plugins,
        receipt: None,
        defer_if_busy: false,
    })?;
    kernel
        .call_service(services::KERNEL_CONTROL, "install_batch", input)
        .await?
        .parse_json()
}

async fn persisted(kernel: &Kernel) -> Result<PersistedPluginsRes, KernelError> {
    kernel
        .call_service(services::KERNEL_CONTROL, "list_persisted", Payload::empty())
        .await?
        .parse_json()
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn install_batch_rolls_back_invalid_slot_then_commits_hidden_slot_and_mount_log()
-> Result<(), Box<dyn Error>> {
    let (kernel, _) = boot_full_kernel_with_options(None, true).await?;
    cancel_background_timers(&kernel).await?;
    kernel.disable("nacho.ui-onboarding").await?;
    let invalid = setup(&kernel).await?;
    let plugins = providers(&kernel)?;
    assert!(deployment_log(&kernel).await?.entries.is_empty());
    let mut broken = plugins.clone();
    broken.push(invalid);
    let error = install(&kernel, broken).await.unwrap_err();
    assert!(
        matches!(&error, KernelError::Plugin { code, message }
        if code == "invalid_surface" && message.contains(INVALID)),
        "{error}"
    );
    assert!(!kernel.has_plugin(INVALID));
    assert!(deployment_log(&kernel).await?.entries.is_empty());
    let rolled_back = persisted(&kernel).await?;
    assert!(rolled_back.plugins.is_empty(), "{rolled_back:?}");
    let committed = install(&kernel, plugins.clone()).await?;
    assert_eq!(committed, json!({"committed":true}));
    let log = deployment_log(&kernel).await?;
    assert_eq!(log.entries.len(), 1);
    assert_eq!(log.entries[0].seq, 1);
    assert!(log.entries[0].data.is_string());
    let saved = persisted(&kernel).await?;
    assert_eq!(saved.plugins.len(), 2);
    for plugin in plugins {
        assert!(
            kernel
                .status()
                .plugins
                .iter()
                .any(|p| p.id == plugin.plugin_id && p.state == PluginState::Active)
        );
        assert!(
            saved
                .plugins
                .iter()
                .any(|p| p.plugin_id == plugin.plugin_id && p.sha256 == plugin.sha256)
        );
    }
    let slot = Payload::json(&json!({"slot":"sidebar_footer"}))?;
    let result = kernel
        .call_service("service.runtime.cloudflare", "render_ui", slot)
        .await?;
    assert_eq!(result.parse_json::<Value>()?, Value::Null);
    assert!(get_snapshot(&kernel).await?.root.is_some());
    Ok(())
}

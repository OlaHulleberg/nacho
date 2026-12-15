pub mod common;

use nacho_host_local::boot_full_kernel;
use nacho_kernel::{Kernel, Payload};
use serde_json::{Value, json};
use std::error::Error;
use std::sync::Arc;

const SHELL: &str = "service.ui.shell";

async fn render(kernel: &Kernel) -> Result<String, Box<dyn Error>> {
    let value: Value = kernel
        .call_service(SHELL, "render_ui", Payload::empty())
        .await?
        .parse_json()?;
    Ok(value.to_string())
}

async fn load_components(kernel: &Kernel) -> Result<(), Box<dyn Error>> {
    for name in ["shell", "onboarding"] {
        let bytes = common::build_wasm(
            &format!("plugins/ui-{name}"),
            &format!("nacho_ui_{name}"),
            "ui-streaming",
            "release",
            &["--release", "--locked"],
        )?;
        let instance = kernel.load_instance_bytes(&bytes)?;
        kernel
            .replace_batch(vec![instance], Arc::new(()), async { Ok(()) }, || Ok(()))
            .await?;
        assert!(render(kernel).await?.contains("Skip — use locally"));
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fresh_workspace_startup_is_removable() -> Result<(), Box<dyn Error>> {
    let path = std::env::temp_dir().join(format!("nacho-startup-{}.sqlite", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let (kernel, _rpc) = boot_full_kernel(Some(&path)).await?;
    let extensions: Value = kernel
        .call_service(SHELL, "list_extensions", Payload::empty())
        .await?
        .parse_json()?;
    let slots = extensions["slot_providers"]
        .as_array()
        .ok_or("missing providers")?;
    let startup = slots
        .iter()
        .find(|p| p["slot"] == "startup")
        .ok_or("missing startup")?;
    let entry = slots
        .iter()
        .find(|p| p["slot"] == "onboarding:entry")
        .ok_or("missing entry")?;
    let visible = |window: &str| window.contains("Skip — use locally");
    assert!(visible(&render(&kernel).await?));
    for provider in [startup, entry] {
        let id = provider["plugin_id"].as_str().ok_or("missing plugin")?;
        kernel.disable(id).await?;
        assert!(render(&kernel).await?.contains("shell-stage-chat"));
        kernel.enable(id).await?;
        assert!(visible(&render(&kernel).await?));
    }
    load_components(&kernel).await?;
    let service = startup["service"].as_str().ok_or("missing service")?;
    let input = json!({"plugin_id":startup["plugin_id"],"service":service,"surface_id":startup["id"],"action_id":"local"});
    let result: Value = kernel
        .call_service(service, "ui_action", Payload::json(&input)?)
        .await?
        .parse_json()?;
    assert_eq!(result["ok"], true);
    assert!(render(&kernel).await?.contains("shell-stage-chat"));
    drop(kernel);
    for suffix in ["", "-shm", "-wal"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
    Ok(())
}

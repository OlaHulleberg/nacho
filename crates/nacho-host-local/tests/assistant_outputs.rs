use std::error::Error;
use std::path::Path;

use nacho_contracts::services;
use nacho_contracts::session::GetEventsRes;
use nacho_contracts::ui::UiActionReq;
use nacho_host_local::boot_full_kernel;
use nacho_host_local::client::UiTransport;
use nacho_kernel::{Kernel, Payload};
use serde_json::{Value, json};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

async fn call(kernel: &Kernel, service: &str, method: &str, input: Value) -> Result<Value> {
    Ok(kernel
        .call_service(service, method, Payload::json(&input)?)
        .await?
        .parse_json()?)
}

async fn publish(kernel: &Kernel, root: &Path) -> Result<UiActionReq> {
    let project = call(
        kernel,
        services::PROJECTS,
        "add",
        json!({
            "path": root, "name": "Output test"
        }),
    )
    .await?;
    call(
        kernel,
        services::SESSION,
        "create_session",
        json!({"id":"thread"}),
    )
    .await?;
    call(
        kernel,
        services::PROJECTS,
        "bind_session",
        json!({
            "session_id":"thread", "project_id":project["id"]
        }),
    )
    .await?;
    let request = json!({
        "session_id": "thread", "tool_name": "attach_file",
        "arguments": {"path":"plot.png"}
    });
    let result = call(kernel, services::TOOLS, "invoke", request).await?;
    assert_eq!(result["ok"], true, "{result}");
    assert!(result.to_string().len() < 512);
    let events = call(
        kernel,
        services::SESSION,
        "get_events",
        json!({"session_id":"thread"}),
    )
    .await?;
    assert!(events.to_string().len() < 2048);
    let events: GetEventsRes = serde_json::from_value(events)?;
    let file = events
        .events
        .iter()
        .find(|e| e.kind == "assistant_attachment")
        .ok_or("missing output")?;
    assert_eq!(file.payload["mime_type"], "image/png");
    Ok(UiActionReq {
        surface_id: "download".into(),
        plugin_id: "nacho.ui.conversation".into(),
        service: "service.ui.conversation".into(),
        action_id: "download_file".into(),
        payload: json!({"session_id":"thread", "name":"plot.png", "id":file.payload["id"]}),
    })
}

#[tokio::test]
async fn attachment_survives_restart_without_a_workspace_and_never_overwrites() -> Result<()> {
    let dir = std::env::temp_dir().join(format!("nacho-output-{}", std::process::id()));
    std::fs::create_dir(&dir)?;
    let db = dir.join("session.sqlite");
    let source = dir.join("plot.png");
    let original = vec![0xff; 1_600_007];
    std::fs::write(&source, &original)?;
    let mut req = {
        let (kernel, _rpc) = boot_full_kernel(Some(&db)).await?;
        publish(&kernel, &dir).await?
    };
    std::fs::remove_file(source)?;
    let (kernel, _rpc) = boot_full_kernel(Some(&db)).await?;
    let client = UiTransport::InProcess { kernel };
    let saved = dir.join("saved.png");
    client.save_download(&req, &saved).await?;
    assert_eq!(std::fs::read(&saved)?, original);
    std::fs::write(&saved, b"preserve")?;
    assert!(client.save_download(&req, &saved).await.is_err());
    assert_eq!(std::fs::read(&saved)?, b"preserve");
    req.payload["session_id"] = json!("another-thread");
    assert!(!client.dispatch_ui_action(&req).await?.ok);
    drop(client);
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

use std::error::Error;
use nacho_contracts::protocol::PluginToggleReq;
use nacho_contracts::services;
use nacho_contracts::tools::{InvokeToolReq, InvokeToolRes, ListToolsRes};
use nacho_contracts::ui::UiSnapshot;
use nacho_host_local::boot_full_kernel;
use nacho_kernel::{Kernel, Payload};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

async fn call_json<T: DeserializeOwned>(
    kernel: &Kernel,
    service: &str,
    method: &str,
    body: &Value,
) -> Result<T, Box<dyn Error>> {
    let payload = if body.is_null() {
        Payload::empty()
    } else {
        Payload::json(body)?
    };
    let out = kernel.call_service(service, method, payload).await?;
    Ok(out.parse_json()?)
}

async fn invoke_tool(
    kernel: &Kernel,
    name: &str,
    arguments: Value,
) -> Result<InvokeToolRes, Box<dyn Error>> {
    let req = InvokeToolReq {
        session_id: "devtools-e2e".to_owned(),
        tool_name: name.to_owned(),
        arguments,
    invocation: None,
    };
    call_json(kernel, services::TOOLS, "invoke", &serde_json::to_value(req)?).await
}

async fn tool_names(kernel: &Kernel) -> Result<Vec<String>, Box<dyn Error>> {
    let list: ListToolsRes =
        call_json(kernel, services::TOOLS, "list_defs", &Value::Null).await?;
    Ok(list.tools.into_iter().map(|tool| tool.name).collect())
}

async fn verify_docs_and_live_ui(kernel: &Kernel) -> Result<(), Box<dyn Error>> {
    let docs = invoke_tool(kernel, "nacho_docs", json!({ "topic": "ui" })).await?;
    assert!(docs.ok);
    assert!(docs.output.contains("header_extra"));
    assert!(docs.output.contains("ThemePatch"));

    let themed = invoke_tool(kernel, "ui_set_theme", json!({ "accent": "#ff6600" })).await?;
    assert!(themed.ok);

    let surfaced = invoke_tool(
        kernel,
        "ui_register_surface",
        json!({
            "surface_id": "live-status-bar",
            "slot": "status_bar",
            "priority": 20,
            "root": { "type": "text", "value": "Live Custom Bar" }
        }),
    )
    .await?;
    assert!(surfaced.ok);

    let snapshot: UiSnapshot = call_json(kernel, services::UI, "get_snapshot", &Value::Null).await?;
    assert_eq!(snapshot.theme.accent.as_deref(), Some("#ff6600"));
    assert!(serde_json::to_string(&snapshot)?.contains("Live Custom Bar"));
    Ok(())
}

async fn verify_scope_enforcement(kernel: &Kernel) -> Result<(), Box<dyn Error>> {
    let _: Value = call_json(
        kernel,
        services::DEVTOOLS,
        "set_permission",
        &json!({ "scope": "live_ui", "enabled": false }),
    )
    .await?;
    let blocked = invoke_tool(kernel, "ui_set_theme", json!({ "accent": "#00ff00" })).await?;
    assert!(!blocked.ok);
    let narrowed = tool_names(kernel).await?;
    assert!(!narrowed.iter().any(|name| name == "ui_set_theme"));
    assert!(narrowed.iter().any(|name| name == "nacho_docs"));
    Ok(())
}

async fn verify_reset_and_disable(kernel: &Kernel) -> Result<(), Box<dyn Error>> {
    let _: Value = call_json(kernel, services::DEVTOOLS, "reset_overrides", &Value::Null).await?;
    let reset: UiSnapshot = call_json(kernel, services::UI, "get_snapshot", &Value::Null).await?;
    assert_ne!(reset.theme.accent.as_deref(), Some("#ff6600"));
    assert!(!serde_json::to_string(&reset)?.contains("Live Custom Bar"));

    let _: Value = call_json(
        kernel,
        services::KERNEL_CONTROL,
        "disable_plugin",
        &serde_json::to_value(PluginToggleReq {
            plugin_id: "nacho.plugin-devtools".to_owned(),
        })?,
    )
    .await?;
    let after_disable = tool_names(kernel).await?;
    assert!(!after_disable.iter().any(|name| name == "nacho_docs"));
    let degraded: UiSnapshot = call_json(kernel, services::UI, "get_snapshot", &Value::Null).await?;
    assert!(degraded.root.is_some());
    Ok(())
}

#[tokio::test]
async fn plugin_devtools_mounts_live_edits_ui_and_enforces_scopes() -> Result<(), Box<dyn Error>> {
    let (kernel, _rpc) = boot_full_kernel(None).await?;
    kernel.disable("nacho.ui-onboarding").await?;
    let names = tool_names(&kernel).await?;
    for expected in [
        "nacho_docs",
        "plugin_list",
        "ui_set_theme",
        "ui_register_surface",
        "plugin_scaffold",
    ] {
        assert!(names.iter().any(|name| name == expected), "missing {expected}");
    }
    verify_docs_and_live_ui(&kernel).await?;
    verify_scope_enforcement(&kernel).await?;
    verify_reset_and_disable(&kernel).await?;
    Ok(())
}

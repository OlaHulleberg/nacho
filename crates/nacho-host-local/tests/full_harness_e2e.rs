use std::error::Error;
use std::fs;
use std::process::Command;

use nacho_contracts::projects::{AddProjectReq, GitDiffReq, GitStatusRes, ProjectInfo};
use nacho_contracts::protocol::PluginUnloadReq;
use nacho_contracts::providers::{KeySource, ProviderStateRes, SaveProviderReq};
use nacho_contracts::services;
use nacho_contracts::tools::{InvokeToolReq, InvokeToolRes, ListToolsRes};
use nacho_contracts::ui::{UiActionReq, UiActionRes, UiNode, UiSnapshot};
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

async fn ui_action(
    kernel: &Kernel,
    service: &str,
    action_id: &str,
    payload: Value,
) -> Result<UiActionRes, Box<dyn Error>> {
    let req = UiActionReq {
        surface_id: "e2e".to_owned(),
        plugin_id: String::new(),
        service: service.to_owned(),
        action_id: action_id.to_owned(),
        payload,
    };
    call_json(kernel, services::UI, "dispatch_action", &serde_json::to_value(req)?).await
}

fn find_dropdown<'a>(node: &'a UiNode, target_id: &str) -> Option<&'a UiNode> {
    match node {
        UiNode::Dropdown { id, .. } if id == target_id => Some(node),
        UiNode::Box { children, .. }
        | UiNode::Scroll { children, .. }
        | UiNode::Column { children, .. }
        | UiNode::Row { children, .. }
        | UiNode::Grid { children, .. }
        | UiNode::Card { children, .. }
        | UiNode::Collapsible { children, .. } => {
            children.iter().find_map(|child| find_dropdown(child, target_id))
        }
        UiNode::Composer {
            bottom_left,
            bottom_right,
            ..
        } => bottom_left
            .iter()
            .chain(bottom_right.iter())
            .find_map(|child| find_dropdown(child, target_id)),
        _ => None,
    }
}

fn has_grid(node: &UiNode) -> bool {
    match node {
        UiNode::Grid { children, .. } => !children.is_empty(),
        UiNode::Box { children, .. }
        | UiNode::Scroll { children, .. }
        | UiNode::Column { children, .. }
        | UiNode::Row { children, .. }
        | UiNode::Card { children, .. }
        | UiNode::Collapsible { children, .. } => children.iter().any(has_grid),
        _ => false,
    }
}

async fn verify_providers_are_pluggable(kernel: &Kernel) -> Result<(), Box<dyn Error>> {
    let state: ProviderStateRes =
        call_json(kernel, services::PROVIDERS, "get_state", &Value::Null).await?;
    assert_eq!(state.providers.len(), 6);
    for id in ["anthropic", "deepseek", "openai", "openrouter", "gemini"] {
        let preset = state
            .providers
            .iter()
            .find(|p| p.id == id)
            .ok_or("missing provider preset")?;
        assert_eq!(preset.key_source, KeySource::Missing);
    }
    let save = SaveProviderReq {
        provider_id: "anthropic".to_owned(),
        model: Some("claude-sonnet-4-5".to_owned()),
        api_key: Some("sk-ant-test-1234567890".to_owned()),
        base_url: None,
    };
    let saved: ProviderStateRes = call_json(
        kernel,
        services::PROVIDERS,
        "save_provider",
        &serde_json::to_value(save)?,
    )
    .await?;
    assert!(saved.ready);
    assert_eq!(saved.active_provider_id, "anthropic");

    let unload = PluginUnloadReq {
        plugin_id: "nacho.provider.openai".to_owned(),
    };
    let _: Value = call_json(
        kernel,
        services::KERNEL_CONTROL,
        "unload_plugin",
        &serde_json::to_value(unload)?,
    )
    .await?;
    let after: ProviderStateRes =
        call_json(kernel, services::PROVIDERS, "get_state", &Value::Null).await?;
    assert_eq!(after.providers.len(), 5);
    assert!(!after.providers.iter().any(|p| p.id == "openai"));
    Ok(())
}

async fn verify_dropdowns(kernel: &Kernel) -> Result<(), Box<dyn Error>> {
    let snap: UiSnapshot = call_json(kernel, services::UI, "get_snapshot", &Value::Null).await?;
    let root = snap.root.as_ref().ok_or("missing root")?;
    assert!(!serde_json::to_string(&snap)?.contains("mock-v1"));
    let rt_dd = find_dropdown(root, "composer-runtime-dd").ok_or("missing runtime dropdown")?;
    assert!(matches!(rt_dd, UiNode::Dropdown { menu_animation: Some(_), items, .. } if items.len() >= 2));
    let model_dd = find_dropdown(root, "composer-model-dd").ok_or("missing model dropdown")?;
    assert!(matches!(model_dd, UiNode::Dropdown { menu_animation: Some(_), .. }));
    Ok(())
}

async fn verify_app_store_theme_swap(kernel: &Kernel) -> Result<(), Box<dyn Error>> {
    let _ = ui_action(kernel, "service.ui.shell", "set_view", json!({ "view": "marketplace" })).await?;
    let market_snap: UiSnapshot =
        call_json(kernel, services::UI, "get_snapshot", &Value::Null).await?;
    assert!(has_grid(market_snap.root.as_ref().ok_or("missing market root")?));

    let res = ui_action(
        kernel,
        services::MARKETPLACE,
        "install_catalog",
        json!({ "id": "nacho.theme.tokyo-night" }),
    )
    .await?;
    assert!(res.ok);
    let themed: UiSnapshot = call_json(kernel, services::UI, "get_snapshot", &Value::Null).await?;
    assert_eq!(themed.theme.accent.as_deref(), Some("#7AA2F7"));

    let removed = ui_action(
        kernel,
        services::MARKETPLACE,
        "remove_catalog",
        json!({ "id": "nacho.theme.tokyo-night" }),
    )
    .await?;
    assert!(removed.ok);
    let restored: UiSnapshot = call_json(kernel, services::UI, "get_snapshot", &Value::Null).await?;
    assert_eq!(restored.theme.accent.as_deref(), Some("#F58220"));
    Ok(())
}

async fn verify_app_store_extensions(kernel: &Kernel) -> Result<(), Box<dyn Error>> {
    let web_fetch = ui_action(
        kernel,
        services::MARKETPLACE,
        "install_catalog",
        json!({ "id": "nacho.tool.web-fetch" }),
    )
    .await?;
    assert!(web_fetch.ok);
    let tools: ListToolsRes = call_json(kernel, services::TOOLS, "list_defs", &Value::Null).await?;
    assert!(tools.tools.iter().any(|t| t.name == "web_fetch"));

    let json_tool = ui_action(
        kernel,
        services::MARKETPLACE,
        "install_catalog",
        json!({ "id": "nacho.tool.json-query" }),
    )
    .await?;
    assert!(json_tool.ok);
    let formatted = invoke_tool(
        kernel,
        "s-real",
        "json_format",
        json!({ "input": "{\"b\":2,\"a\":1}" }),
    )
    .await?;
    assert!(formatted.ok && formatted.output.contains("\"a\": 1"));
    Ok(())
}

async fn invoke_tool(
    kernel: &Kernel,
    session_id: &str,
    tool_name: &str,
    arguments: Value,
) -> Result<InvokeToolRes, Box<dyn Error>> {
    let req = InvokeToolReq {
        session_id: session_id.to_owned(),
        tool_name: tool_name.to_owned(),
        arguments,
    };
    call_json(kernel, services::TOOLS, "invoke", &serde_json::to_value(req)?).await
}

async fn verify_real_workspace_tools_and_git(kernel: &Kernel) -> Result<(), Box<dyn Error>> {
    let temp = std::env::temp_dir().join(format!("nacho-e2e-repo-{}", std::process::id()));
    let _ = fs::remove_dir_all(&temp);
    fs::create_dir_all(&temp)?;
    assert!(Command::new("git").args(["init"]).current_dir(&temp).output()?.status.success());

    let root_str = temp.to_string_lossy().into_owned();
    let add = AddProjectReq {
        path: root_str.clone(),
        name: Some("e2e-repo".to_owned()),
    };
    let project: ProjectInfo =
        call_json(kernel, services::PROJECTS, "add", &serde_json::to_value(add)?).await?;
    let _: Value = call_json(
        kernel,
        services::PROJECTS,
        "bind_session",
        &json!({ "session_id": "s-real", "project_id": project.id }),
    )
    .await?;

    let w = invoke_tool(
        kernel,
        "s-real",
        "write_file",
        json!({ "path": "hello.rs", "content": "fn main() {\n    println!(\"hi\");\n}\n" }),
    )
    .await?;
    assert!(w.ok);
    let e = invoke_tool(
        kernel,
        "s-real",
        "edit_file",
        json!({ "path": "hello.rs", "old_text": "hi", "new_text": "nacho" }),
    )
    .await?;
    assert!(e.ok);
    let c = invoke_tool(kernel, "s-real", "run_command", json!({ "command": "cat hello.rs" })).await?;
    assert!(c.ok && c.output.contains("nacho"));

    let git_status: GitStatusRes = call_json(
        kernel,
        services::PROJECTS,
        "git_status",
        &json!({ "project_id": project.id }),
    )
    .await?;
    assert!(git_status.is_repo && git_status.files.iter().any(|f| f.path == "hello.rs"));

    let diff: nacho_contracts::projects::GitDiffRes = call_json(
        kernel,
        services::GIT_LOCAL,
        "diff",
        &serde_json::to_value(GitDiffReq {
            root: root_str,
            path: Some("hello.rs".to_owned()),
        })?,
    )
    .await?;
    assert!(diff.additions >= 3);
    let _ = fs::remove_dir_all(&temp);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn full_harness_providers_app_store_dropdowns_and_real_tools() -> Result<(), Box<dyn Error>> {
    let (kernel, _rpc) = boot_full_kernel(None).await?;
    verify_providers_are_pluggable(&kernel).await?;
    verify_dropdowns(&kernel).await?;
    verify_app_store_theme_swap(&kernel).await?;
    verify_app_store_extensions(&kernel).await?;
    verify_real_workspace_tools_and_git(&kernel).await?;
    Ok(())
}

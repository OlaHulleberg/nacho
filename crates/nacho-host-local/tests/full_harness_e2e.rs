use std::error::Error;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{StatusCode, header};
use axum::response::Response;
use axum::routing::{get, post};
use futures_util::stream;
use nacho_contracts::agent::{LoopPhase, RunTurnReq, TurnRes};
use nacho_contracts::llm::ModelConfig;
use nacho_contracts::marketplace::{PluginPackage, RegistryIndex};
use nacho_contracts::projects::{AddProjectReq, GitDiffReq, GitStatusRes, ProjectInfo};
use nacho_contracts::protocol::PluginUnloadReq;
use nacho_contracts::providers::{KeySource, ProviderStateRes, SaveProviderReq};
use nacho_contracts::services;
use nacho_contracts::session::{CreateSessionReq, GetEventsReq, GetEventsRes};
use nacho_contracts::storage::{KvGetReq, KvGetRes};
use nacho_contracts::tools::{InvokeToolReq, InvokeToolRes, ListToolsRes};
use nacho_contracts::ui::{UiActionReq, UiActionRes, UiNode, UiSnapshot};
use nacho_host_local::boot_full_kernel;
use nacho_kernel::{Kernel, Payload};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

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
        | UiNode::Clickable { children, .. }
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
        | UiNode::Clickable { children, .. }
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
    assert_eq!(restored.theme.accent.as_deref(), Some("#5271FF"));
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

async fn sse_mock_handler() -> Response<Body> {
    let chunks = vec![
        "data: {\"choices\":[{\"delta\":{\"content\":\"Hello \"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"from \"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"Nacho SSE!\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n",
    ];
    let body_stream = stream::unfold(chunks.into_iter(), |mut iter| async move {
        let next = iter.next()?;
        tokio::time::sleep(Duration::from_millis(60)).await;
        Some((Ok::<_, std::io::Error>(next.as_bytes().to_vec()), iter))
    });
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .body(Body::from_stream(body_stream))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

async fn spawn_sse_server() -> Result<(std::net::SocketAddr, tokio::task::JoinHandle<()>), Box<dyn Error>> {
    let app = Router::new().route("/v1/chat/completions", post(sse_mock_handler));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok((addr, handle))
}

async fn assert_sse_reply_and_cleared_draft(kernel: &Kernel, session_id: &str) -> Result<(), Box<dyn Error>> {
    let events: GetEventsRes = call_json(
        kernel,
        services::SESSION,
        "get_events",
        &serde_json::to_value(GetEventsReq {
            session_id: session_id.to_owned(),
            after_seq: 0,
            limit: None,
        })?,
    )
    .await?;
    let reply = events
        .events
        .iter()
        .rev()
        .find(|e| e.kind == "assistant_message")
        .and_then(|e| e.payload.get("content").and_then(Value::as_str))
        .unwrap_or_default();
    assert_eq!(reply, "Hello from Nacho SSE!");
    let draft: KvGetRes = call_json(
        kernel,
        services::STORAGE,
        "kv_get",
        &serde_json::to_value(KvGetReq {
            namespace: "loop_stream".to_owned(),
            key: session_id.to_owned(),
        })?,
    )
    .await?;
    assert!(draft.value.is_none());
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn token_by_token_sse_streaming_emits_live_deltas_and_clears_draft()
-> Result<(), Box<dyn Error>> {
    let (addr, server) = spawn_sse_server().await?;
    let (kernel, rpc) = boot_full_kernel(None).await?;
    let mut rx = rpc.subscribe_notifications();
    let _: Value = call_json(
        &kernel,
        services::SESSION,
        "create_session",
        &serde_json::to_value(CreateSessionReq {
            id: "s-sse".to_owned(),
            title: "SSE Test".to_owned(),
        })?,
    )
    .await?;
    let turn_req = RunTurnReq {
        session_id: "s-sse".to_owned(),
        prompt: "say hello".to_owned(),
        model_config: ModelConfig {
            provider: "openai-compatible".to_owned(),
            model: "test-stream-model".to_owned(),
            base_url: Some(format!("http://{addr}/v1")),
            api_key: Some("test-key".to_owned()),
            max_tokens: None,
        },
        max_steps: 4,
        step_budget: None,
    };
    let turn: TurnRes = call_json(
        &kernel,
        services::LOOP,
        "run_turn",
        &serde_json::to_value(turn_req)?,
    )
    .await?;
    assert!(matches!(turn.phase, LoopPhase::Completed { .. }));
    let mut delta_events = 0_usize;
    while let Ok(note) = rx.try_recv() {
        if serde_json::to_string(&note)?.contains("agent.delta") {
            delta_events += 1;
        }
    }
    assert!(delta_events >= 2, "expected >=2 agent.delta events, got {delta_events}");
    assert_sse_reply_and_cleared_draft(&kernel, "s-sse").await?;
    server.abort();
    Ok(())
}

async fn spawn_binary_registry(
    wasm_bytes: Vec<u8>,
) -> Result<(std::net::SocketAddr, tokio::task::JoinHandle<()>), Box<dyn Error>> {
    let digest: String = Sha256::digest(&wasm_bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let index = RegistryIndex {
        packages: vec![PluginPackage {
            id: "example.greeter".to_owned(),
            version: "1.0.0".to_owned(),
            description: "Live WASM greeter".to_owned(),
            sha256: digest,
            download_url: format!("http://{addr}/packages/example.greeter/1.0.0.wasm"),
            provides: vec!["service.greeter".to_owned()],
            requires: Vec::new(),
        }],
    };
    let index_json = serde_json::to_string(&index)?;
    let app = Router::new()
        .route(
            "/index.json",
            get(move || {
                let body = index_json.clone();
                async move {
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(body))
                        .unwrap_or_else(|_| Response::new(Body::empty()))
                }
            }),
        )
        .route(
            "/packages/example.greeter/1.0.0.wasm",
            get(move || {
                let bytes = wasm_bytes.clone();
                async move {
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "application/wasm")
                        .body(Body::from(bytes))
                        .unwrap_or_else(|_| Response::new(Body::empty()))
                }
            }),
        );
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok((addr, handle))
}

#[tokio::test(flavor = "multi_thread")]
async fn marketplace_installs_binary_wasm_component_from_registry_and_invokes_it()
-> Result<(), Box<dyn Error>> {
    let wasm_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../plugins/example-greeter/target/wasm32-wasip2/release/example_greeter.wasm");
    if !wasm_path.exists() {
        return Ok(());
    }
    let (addr, server) = spawn_binary_registry(fs::read(&wasm_path)?).await?;
    let (kernel, _rpc) = boot_full_kernel(None).await?;
    let set_url = ui_action(
        &kernel,
        services::MARKETPLACE,
        "set_registry_url",
        json!({ "value": format!("http://{addr}/index.json") }),
    )
    .await?;
    assert!(set_url.ok);
    let install_res = ui_action(
        &kernel,
        services::MARKETPLACE,
        "install_remote",
        json!({ "id": "example.greeter" }),
    )
    .await?;
    assert!(install_res.ok, "install failed: {:?}", install_res.message);
    let greeting: Value =
        call_json(&kernel, "service.greeter", "greet", &json!({ "name": "Cloudflare" })).await?;
    assert_eq!(
        greeting.get("greeting").and_then(Value::as_str),
        Some("Hello from Nacho v1, Cloudflare!")
    );
    let remove_res = ui_action(
        &kernel,
        services::MARKETPLACE,
        "remove_remote",
        json!({ "id": "example.greeter" }),
    )
    .await?;
    assert!(remove_res.ok);
    server.abort();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn provider_refresh_models_fetches_live_openrouter_catalog() -> Result<(), Box<dyn Error>> {
    let app = Router::new().route(
        "/models",
        get(|| async {
            let body = json!({
                "data": [
                    { "id": "z-org/small-model" },
                    { "id": "anthropic/claude-opus-4" },
                    { "id": "deepseek/deepseek-r1" },
                    { "id": "google/gemini-2.5-pro" },
                    { "id": "openai/gpt-4.1" }
                ]
            })
            .to_string();
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body))
                .unwrap_or_else(|_| Response::new(Body::empty()))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let (kernel, _rpc) = boot_full_kernel(None).await?;
    let save = SaveProviderReq {
        provider_id: "openrouter".to_owned(),
        model: None,
        api_key: Some("sk-or-test-1234567890".to_owned()),
        base_url: Some(format!("http://{addr}")),
    };
    let saved: ProviderStateRes = call_json(
        &kernel,
        services::PROVIDERS,
        "save_provider",
        &serde_json::to_value(save)?,
    )
    .await?;
    let openrouter = saved
        .providers
        .iter()
        .find(|p| p.id == "openrouter")
        .ok_or("missing openrouter")?;
    assert_eq!(openrouter.models.len(), 5);
    assert_eq!(openrouter.models[0], "anthropic/claude-opus-4");
    assert_eq!(openrouter.models[4], "z-org/small-model");

    server.abort();
    Ok(())
}

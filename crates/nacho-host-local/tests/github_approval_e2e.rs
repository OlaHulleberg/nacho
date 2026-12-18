#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::error::Error;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use nacho_contracts::services;
use nacho_contracts::tools::ListToolsRes;
use nacho_contracts::session::CreateSessionReq;
use nacho_contracts::ui::UiActionReq;
use nacho_host_local::boot_full_kernel;
use nacho_host_local::boot_full_kernel_with_options;
use nacho_kernel::{Kernel, Payload};
use serde_json::{Value, json};

#[derive(Default)]
struct GithubState {
    account: Mutex<Value>,
}

async fn spawn_github() -> Result<(SocketAddr, Arc<GithubState>), Box<dyn Error>> {
    let state = Arc::new(GithubState::default());
    *state.account.lock().unwrap() = json!({
        "connected":true,"account":"octocat","credential_generation":1,
        "policy_revision":0,"policy":"full_access"
    });
    let app = Router::new()
        .route("/ui/integrations/github", get(account).post(integration))
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok((addr, state))
}

async fn account(State(state): State<Arc<GithubState>>) -> Json<Value> {
    Json(state.account.lock().unwrap().clone())
}

async fn integration(
    State(state): State<Arc<GithubState>>,
    Json(input): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let payload = &input["payload"];
    assert_eq!(input["integration"], "github");
    let mut account = state.account.lock().unwrap();
    if payload["expected_generation"] != account["credential_generation"]
        || payload["expected_policy_revision"] != account["policy_revision"]
    {
        return (StatusCode::CONFLICT, Json(json!({"error":"conflict"})));
    }
    if input["action"] == "set-policy" {
        account["policy"] = payload["policy"].clone();
        account["policy_revision"] = json!(account["policy_revision"].as_u64().unwrap() + 1);
        return (StatusCode::OK, Json(account.clone()));
    }
    panic!("unexpected GitHub settings request {input}");
}

async fn call_json<Req: serde::Serialize, Res: serde::de::DeserializeOwned>(
    kernel: &Kernel,
    service: &str,
    method: &str,
    req: &Req,
) -> Result<Res, Box<dyn Error>> {
    let out = kernel
        .call_service(service, method, Payload::json(req)?)
        .await?;
    Ok(out.parse_json()?)
}

async fn ui_dispatch(kernel: &Kernel, req: UiActionReq) -> Result<Value, Box<dyn Error>> {
    call_json(
        kernel,
        services::UI,
        "dispatch_action",
        &json!({
            "surface_id": req.surface_id,
            "plugin_id": req.plugin_id,
            "service": req.service,
            "action_id": req.action_id,
            "payload": req.payload
        }),
    )
    .await
}

async fn configure_kernel(kernel: &Kernel, github_addr: SocketAddr) -> Result<(), Box<dyn Error>> {
    let _: Value = call_json(
        kernel,
        services::STORAGE,
        "kv_put",
        &json!({
            "namespace":"runtime_cf","key":"config","value":{
                "worker_url":format!("http://{github_addr}"),"account":"test",
                "device_id":"test","api_token":"ndev_test"
            }
        }),
    )
    .await?;
    let _: Value = call_json(
        kernel,
        services::RUNTIMES,
        "register",
        &json!({"target":{
            "id":"cloudflare","label":"Cloud","plugin_id":"nacho.runtime.cloudflare",
            "service":"service.runtime.cloudflare","icon":"cloud","description":"",
            "readiness":"ready","capabilities":["integration_settings_v1"]
        }}),
    )
    .await?;
    let configured: Value = call_json(kernel, services::GITHUB, "status", &Value::Null).await?;
    assert_eq!(configured["account"], "octocat");
    Ok(())
}

async fn create_session(kernel: &Kernel, id: &str) -> Result<(), Box<dyn Error>> {
    let _: Value = call_json(
        kernel,
        services::SESSION,
        "create_session",
        &CreateSessionReq {
            id: id.to_owned(),
            title: format!("GitHub settings {id}"),
        },
    )
    .await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn custom_github_agent_tools_are_removed_and_cli_tools_stay_available()
-> Result<(), Box<dyn Error>> {
    let (github_addr, _github) = spawn_github().await?;
    let (kernel, _rpc) = boot_full_kernel(None).await?;
    create_session(&kernel, "s1").await?;
    configure_kernel(&kernel, github_addr).await?;
    let tools: ListToolsRes = call_json(&kernel, services::TOOLS, "list_defs", &Value::Null).await?;
    assert!(
        tools
            .tools
            .iter()
            .all(|tool| !tool.name.starts_with("github_")),
        "custom GitHub tools must not be registered"
    );
    assert!(tools.tools.iter().any(|tool| tool.name == "run_command"));
    let version = call_json::<_, nacho_contracts::projects::ShellRunRes>(
        &kernel,
        services::SHELL_LOCAL,
        "run",
        &json!({
            "cwd": ".",
            "command": "git --version",
            "session_id": "s1",
            "timeout_ms": 5000
        }),
    )
    .await?;
    assert_eq!(version.exit_code, 0, "{version:?}");
    let page: Value = call_json(
        &kernel,
        services::GITHUB,
        "render_ui",
        &json!({"slot": "settings:github"}),
    )
    .await?;
    assert!(page.to_string().contains("Connected as octocat"));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn github_write_policy_persists_across_restart() -> Result<(), Box<dyn Error>> {
    let (github_addr, _github) = spawn_github().await?;
    let dir = std::env::temp_dir().join(format!("nacho-github-persist-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)?;
    let db = dir.join("nacho.sqlite");
    let (kernel, _rpc) = boot_full_kernel_with_options(Some(&db), false).await?;
    create_session(&kernel, "s1").await?;
    configure_kernel(&kernel, github_addr).await?;
    let state: Value = call_json(&kernel, services::GITHUB, "write_state", &Value::Null).await?;
    assert_eq!(state["write_policy"], "full_access");
    let ask = ui_dispatch(
        &kernel,
        UiActionReq {
            surface_id: "e2e".to_owned(),
            plugin_id: String::new(),
            service: services::GITHUB.to_owned(),
            action_id: "set_write_policy".to_owned(),
            payload: json!({"policy": "ask"}),
        },
    )
    .await?;
    assert!(ask["ok"] == true, "{ask}");
    drop(kernel);
    let (restarted, _rpc) = boot_full_kernel_with_options(Some(&db), false).await?;
    configure_kernel(&restarted, github_addr).await?;
    let state: Value =
        call_json(&restarted, services::GITHUB, "write_state", &Value::Null).await?;
    assert_eq!(state["write_policy"], "ask");
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

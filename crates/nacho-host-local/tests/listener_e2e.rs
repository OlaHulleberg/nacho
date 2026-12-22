#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::time::Duration;

use nacho_contracts::services;
use nacho_host_local::{boot_full_kernel, build_router_with_token};
use nacho_kernel::{Kernel, Payload};
use serde_json::{Value, json};

const BODY: &str = r#"{"repository":{"full_name":"octo/review"},"action":"opened","number":42}"#;
const SIGNATURE: &str = "sha256=bcb26042f5280646ed2df9cf1618d58bfb63aaa10a4e1da875ab08999e4c85b1";

async fn call(kernel: &Kernel, service: &str, method: &str, input: Value) -> Value {
    kernel
        .call_service(service, method, Payload::json(&input).unwrap())
        .await
        .unwrap()
        .parse_json()
        .unwrap()
}

async fn setup(kernel: &Kernel) -> Value {
    call(
        kernel,
        services::SESSION,
        "create_session",
        json!({
            "id":"review", "title":"Review"
        }),
    )
    .await;
    call(
        kernel,
        services::LOOP,
        "run_turn",
        json!({
            "session_id":"review","prompt":"hello","model_config":{"provider":"mock","model":"test"}
        }),
    )
    .await;
    let catalog = call(kernel, services::TOOLS, "list_defs", json!({})).await;
    assert!(
        catalog["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == "listener_create")
    );
    let result = call(kernel, services::TOOLS, "invoke", json!({
        "session_id":"review","tool_name":"listener_create",
        "arguments":{
            "name":"New pull requests","repository":"octo/review","events":["pull_request.opened"],
            "code":"if payload.number > 0 { \"Review #\" + payload.number } else { false }"
        }
    })).await;
    assert_eq!(result["ok"], true, "{result}");
    let listener: Value = serde_json::from_str(result["output"].as_str().unwrap()).unwrap();
    let binding = listener["secret_binding"].clone();
    let plugin = nacho_github::GithubNativePlugin::new().with_webhook_secrets(move |name| {
        (binding == name).then(|| "test-hook-signing-key-only".into())
    });
    kernel
        .reload_plugin("nacho.github", Arc::new(plugin), None)
        .await
        .unwrap();
    listener
}

async fn post(url: &str, body: &str) -> u16 {
    reqwest::Client::new()
        .post(url)
        .header("X-GitHub-Event", "pull_request")
        .header("X-GitHub-Delivery", "test-delivery")
        .header("X-Hub-Signature-256", SIGNATURE)
        .body(body.to_owned())
        .send()
        .await
        .unwrap()
        .status()
        .as_u16()
}

async fn wait_for_wake(kernel: &Kernel, id: &Value) -> Result<(), String> {
    for _ in 0..100 {
        let log = call(
            kernel,
            services::SESSION,
            "get_events",
            json!({
                "session_id":"review","after_seq":0
            }),
        )
        .await;
        let wakes: Vec<_> = log["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["kind"] == "user_message" && e["payload"]["automation"]["id"] == *id)
            .collect();
        if let Some(wake) = wakes.first() {
            assert_eq!(wakes.len(), 1);
            assert_eq!(wake["payload"]["content"], "Review #42");
            assert_eq!(wake["payload"]["automation"]["event"], "pull_request");
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let status = call(
        kernel,
        services::AUTOMATIONS,
        "invoke_tool",
        json!({
            "session_id":"review","tool_name":"listener_list","arguments":{}
        }),
    )
    .await;
    Err(format!("Missing automation event in session log: {status}"))
}

#[tokio::test(flavor = "multi_thread")]
async fn signed_post_only_wakes_target_once_and_normal_routes_stay_private() {
    let (kernel, rpc) = boot_full_kernel(None).await.unwrap();
    let listener = setup(&kernel).await;
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", socket.local_addr().unwrap());
    let router = build_router_with_token(kernel.clone(), rpc, Some("private".into()));
    tokio::spawn(async move { axum::serve(socket, router).await.unwrap() });
    let url = format!("{base}{}", listener["webhook_url"].as_str().unwrap());
    assert_eq!(
        post(&format!("{base}/sessions/review/turn"), BODY).await,
        401
    );
    assert_eq!(post(&url, &"x".repeat(1_048_577)).await, 413);
    assert_eq!(post(&url, &format!("{BODY} ")).await, 401);
    assert_eq!(post(&url.replace("/review/", "/other/"), BODY).await, 401);
    assert_eq!(post(&url, BODY).await, 202);
    assert_eq!(post(&url, BODY).await, 204);
    wait_for_wake(&kernel, &listener["id"]).await.unwrap();
}

#![allow(clippy::unwrap_used)]

use axum::{Json, Router, extract::State, routing::get};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nacho_contracts::services;
use nacho_host_local::boot_full_kernel;
use nacho_kernel::{Kernel, Payload};
use serde_json::{Value, json};

const BODY: &str = r#"{"repository":{"full_name":"octo/review"},"action":"opened","number":42}"#;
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
    serde_json::from_str(result["output"].as_str().unwrap()).unwrap()
}

type Calls = Arc<Mutex<Vec<Value>>>;

async fn account() -> Json<Value> {
    Json(
        json!({"connected":true,"account":"octocat","credential_generation":1,
        "policy_revision":7,"policy":"full_access"}),
    )
}

async fn integration(State(calls): State<Calls>, Json(input): Json<Value>) -> Json<Value> {
    let payload = &input["payload"];
    let mut calls = calls.lock().unwrap();
    calls.push(input.clone());
    if input["action"] == "sync-hook" {
        return Json(json!({"hook_id":123,"local":true,"deleted":payload["delete"]}));
    }
    assert_eq!(input["action"], "pull-hook");
    if payload["ack"].is_string() || calls.iter().any(|c| c["payload"]["ack"] == "1") {
        return Json(json!({"request":null}));
    }
    Json(json!({"receipt":"1","request":{
        "session":"review","id":payload["id"],"delivery":"test-1","event":"pull_request","body":BODY
    }}))
}

async fn configure(kernel: &Kernel) -> Calls {
    let calls = Calls::default();
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", socket.local_addr().unwrap());
    let router = Router::new()
        .route("/ui/integrations/github", get(account).post(integration))
        .with_state(calls.clone());
    tokio::spawn(async move { axum::serve(socket, router).await.unwrap() });
    call(
        kernel,
        services::STORAGE,
        "kv_put",
        json!({
            "namespace":"runtime_cf","key":"config","value":{
                "worker_url":base,"account":"test","device_id":"test","api_token":"ndev_test"
            }
        }),
    )
    .await;
    call(
        kernel,
        services::RUNTIMES,
        "register",
        json!({"target":{
            "id":"cloudflare","label":"Cloud","plugin_id":"nacho.runtime.cloudflare",
            "service":"service.runtime.cloudflare","icon":"cloud","description":"",
            "readiness":"ready","capabilities":["integration_settings_v1"]
        }}),
    )
    .await;
    calls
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
async fn managed_hook_roundtrip_through_tools_and_desktop_worker_bridge() {
    let (kernel, _rpc) = boot_full_kernel(None).await.unwrap();
    let calls = configure(&kernel).await;
    let listener = setup(&kernel).await;
    assert_eq!(listener["hook_id"], 123);
    assert_eq!(listener["delivery"], "desktop");
    assert_eq!(listener["status"], "active");
    assert!(!listener.to_string().contains("secret"));
    wait_for_wake(&kernel, &listener["id"]).await.unwrap();
    let recorded = calls.lock().unwrap().clone();
    assert_eq!(recorded[0]["action"], "sync-hook");
    let payload = &recorded[0]["payload"];
    assert_eq!(payload["expected_generation"], 1);
    assert_eq!(payload["expected_policy_revision"], 7);
    assert_eq!(payload["repository"], "octo/review");
    assert_eq!(payload["events"], json!(["pull_request"]));
    assert_eq!(payload["active"], true);
    assert!(recorded.iter().any(|c| c["payload"]["ack"] == "1"));
    for (service, method) in [
        (services::GITHUB, "sync_hook"),
        (services::GITHUB, "submit_listener"),
        (services::AUTOMATIONS, "apply_listener"),
        (services::AUTOMATIONS, "receive_webhook"),
        (services::GITHUB, "pull_hook"),
    ] {
        assert!(
            kernel
                .call_service(service, method, Payload::json(payload).unwrap())
                .await
                .is_err()
        );
    }
    let removed = call(
        &kernel,
        services::TOOLS,
        "invoke",
        json!({
            "session_id":"review","tool_name":"listener_delete","arguments":{"id":listener["id"]}
        }),
    )
    .await;
    assert_eq!(removed["ok"], true, "{removed}");
    assert!(
        calls
            .lock()
            .unwrap()
            .iter()
            .any(|c| c["payload"]["delete"] == true)
    );
}

use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode};
use serde_json::{Value, json};
use tower::ServiceExt;

use crate::router;

#[path = "transfer_tests.rs"]
mod transfer;
use crate::state::AppState;

async fn call_json(app: &axum::Router, method: Method, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let req_body = match body {
        Some(v) => Body::from(v.to_string()),
        None => Body::empty(),
    };
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .body(req_body)
        .unwrap_or_else(|_| unreachable!());
    let resp = app.clone().oneshot(req).await.unwrap_or_else(|_| unreachable!());
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap_or_default();
    let parsed = serde_json::from_slice(&bytes).unwrap_or(Value::String(
        String::from_utf8_lossy(&bytes).into_owned(),
    ));
    (status, parsed)
}

fn new_test_app() -> (tempfile::TempDir, axum::Router) {
    let dir = tempfile::tempdir().unwrap_or_else(|_| unreachable!());
    let ws = dir.path().join("workspace");
    let cargo_home = dir.path().join("cargo");
    let persist_dir = dir.path().join("persist");
    let tmp_dir = dir.path().join("tmp");
    std::fs::create_dir_all(&ws).unwrap_or_else(|_| unreachable!());
    std::fs::create_dir_all(&cargo_home).unwrap_or_else(|_| unreachable!());
    std::fs::create_dir_all(&persist_dir).unwrap_or_else(|_| unreachable!());
    std::fs::create_dir_all(&tmp_dir).unwrap_or_else(|_| unreachable!());
    let app = router(AppState::new(ws, cargo_home, persist_dir, tmp_dir));
    (dir, app)
}

#[tokio::test]
async fn health_advertises_owner_and_exec_streams_output() {
    let (_dir, app) = new_test_app();
    let (status, health) = call_json(&app, Method::GET, "/health", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        health["capabilities"],
        json!(["workspace_v2", "baseline_overlay_v1"])
    );
    let (status, stream_val) = call_json(
        &app,
        Method::POST,
        "/exec/stream",
        Some(json!({ "command": "echo streamed-ok" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let raw = stream_val.as_str().unwrap_or_default();
    assert!(raw.contains("streamed-ok"));
    assert!(raw.contains("\"type\":\"done\""));
}

#[path = "workspace_tests.rs"]
mod workspace;

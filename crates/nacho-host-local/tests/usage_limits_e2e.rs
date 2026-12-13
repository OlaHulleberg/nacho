#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines, clippy::cognitive_complexity)]

use std::error::Error;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::get;
use nacho_contracts::providers::SaveProviderReq;
use nacho_contracts::services;
use nacho_contracts::usage::{UsageLimitsRes, UsageWindowKind};
use nacho_host_local::boot_full_kernel_with_options;
use nacho_kernel::{Kernel, Payload};
use serde_json::json;
use tokio::net::TcpListener;

struct MockServerState {
    status: StatusCode,
    body: String,
    seen_auth: Vec<Option<String>>,
    seen_accept: Vec<Option<String>>,
}

async fn handle_usage(
    State(state): State<Arc<Mutex<MockServerState>>>,
    headers: HeaderMap,
) -> (StatusCode, String) {
    let mut guard = state.lock().unwrap();
    let auth = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let accept = headers
        .get("accept")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    guard.seen_auth.push(auth);
    guard.seen_accept.push(accept);
    (guard.status, guard.body.clone())
}

async fn spawn_mock_usage_server(
    initial_body: &str,
) -> Result<(SocketAddr, Arc<Mutex<MockServerState>>), Box<dyn Error>> {
    let state = Arc::new(Mutex::new(MockServerState {
        status: StatusCode::OK,
        body: initial_body.to_owned(),
        seen_auth: Vec::new(),
        seen_accept: Vec::new(),
    }));
    let app = Router::new()
        .route("/inference/go/v1/usage", get(handle_usage))
        .with_state(state.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok((addr, state))
}

async fn refresh_limits(kernel: &Kernel, force: bool) -> Result<UsageLimitsRes, Box<dyn Error>> {
    let res = kernel
        .call_service(
            services::USAGE,
            "refresh_limits",
            Payload::json(&json!({ "force": force }))?,
        )
        .await?
        .parse_json()?;
    Ok(res)
}

#[tokio::test]
async fn opencode_go_usage_limits_end_to_end_over_live_http() -> Result<(), Box<dyn Error>> {
    let documented = r#"{
        "usage": {
            "rolling": { "status": "ok", "percent": 30, "resetsAt": "2026-11-21T15:00:00.000Z" },
            "weekly":  { "status": "rate-limited", "percent": 100, "resetsAt": "2026-11-23T00:00:00.000Z" },
            "monthly": { "status": "ok", "percent": 50, "resetsAt": "2026-12-01T00:00:00.000Z" }
        }
    }"#;
    let (addr, server_state) = spawn_mock_usage_server(documented).await?;
    let (kernel, _rpc) = boot_full_kernel_with_options(None, true).await?;

    let unconfigured = refresh_limits(&kernel, true).await?;
    assert!(
        unconfigured
            .snapshots
            .iter()
            .all(|s| s.source_id != "opencode-go")
    );
    assert!(server_state.lock().unwrap().seen_auth.is_empty());

    let secret_key = "e2e-live-go-secret-token";
    kernel
        .call_service(
            services::PROVIDERS,
            "save_provider",
            Payload::json(&SaveProviderReq {
                provider_id: "opencode-go".to_owned(),
                model: Some("glm-5.3".to_owned()),
                api_key: Some(secret_key.to_owned()),
                base_url: Some(format!("http://{addr}/inference/go/openai/v1")),
                account_id: None,
            })?,
        )
        .await?;

    let live = refresh_limits(&kernel, true).await?;
    let snap = live
        .snapshots
        .iter()
        .find(|s| s.source_id == "opencode-go")
        .expect("opencode-go snapshot");
    assert_eq!(snap.source_label, "OpenCode Go");
    assert_eq!(snap.host_id, "direct");
    assert_eq!(snap.detail, None);
    assert_eq!(snap.windows.len(), 3);
    assert_eq!(snap.windows[0].kind, UsageWindowKind::Session);
    assert_eq!(snap.windows[0].used_percent, 30.0);
    assert_eq!(snap.windows[0].window_duration_mins, Some(300));
    assert_eq!(snap.windows[0].resets_at_ms, Some(1_795_273_200_000));
    assert_eq!(snap.windows[1].kind, UsageWindowKind::Weekly);
    assert_eq!(snap.windows[1].used_percent, 100.0);
    assert_eq!(snap.windows[1].window_duration_mins, Some(10_080));
    assert_eq!(snap.windows[2].kind, UsageWindowKind::Monthly);
    assert_eq!(snap.windows[2].used_percent, 50.0);
    assert_eq!(snap.windows[2].window_duration_mins, Some(43_200));

    {
        let guard = server_state.lock().unwrap();
        assert_eq!(guard.seen_auth.len(), 1);
        assert_eq!(
            guard.seen_auth[0].as_deref(),
            Some("Bearer e2e-live-go-secret-token")
        );
        assert_eq!(guard.seen_accept[0].as_deref(), Some("application/json"));
    }

    let cached = refresh_limits(&kernel, false).await?;
    assert!(cached.snapshots.iter().any(|s| s.source_id == "opencode-go"));
    assert_eq!(server_state.lock().unwrap().seen_auth.len(), 1);

    let ui = kernel
        .call_service(services::USAGE, "render_ui", Payload::empty())
        .await?
        .parse_json::<serde_json::Value>()?
        .to_string();
    assert!(ui.contains("OpenCode Go"));
    assert!(ui.contains("5-hour rolling"));
    assert!(ui.contains("Weekly"));
    assert!(ui.contains("Monthly"));
    assert!(!ui.contains(secret_key));

    {
        let mut guard = server_state.lock().unwrap();
        guard.status = StatusCode::UNAUTHORIZED;
        guard.body =
            r#"{"type":"error","error":{"type":"AuthError","message":"Unauthorized"}}"#.to_owned();
    }
    let err401 = refresh_limits(&kernel, true).await?;
    let snap401 = err401
        .snapshots
        .iter()
        .find(|s| s.source_id == "opencode-go")
        .expect("401 snapshot");
    assert!(snap401.windows.is_empty());
    assert_eq!(
        snap401.detail.as_deref(),
        Some("Invalid OpenCode Go API key.")
    );
    assert!(!serde_json::to_string(&err401)?.contains(secret_key));

    {
        let mut guard = server_state.lock().unwrap();
        guard.status = StatusCode::FORBIDDEN;
        guard.body = r#"{"type":"error","error":{"type":"SubscriptionError","message":"No active OpenCode Go subscription"}}"#.to_owned();
    }
    let err403 = refresh_limits(&kernel, true).await?;
    let snap403 = err403
        .snapshots
        .iter()
        .find(|s| s.source_id == "opencode-go")
        .expect("403 snapshot");
    assert!(snap403.windows.is_empty());
    assert_eq!(
        snap403.detail.as_deref(),
        Some("No active OpenCode Go subscription")
    );

    kernel
        .call_service(
            services::KERNEL_CONTROL,
            "disable_plugin",
            Payload::json(&json!({ "plugin_id": "nacho.provider.opencode-go" }))?,
        )
        .await?;
    let after_disable = refresh_limits(&kernel, true).await?;
    assert!(
        after_disable
            .snapshots
            .iter()
            .all(|s| s.source_id != "opencode-go")
    );
    Ok(())
}

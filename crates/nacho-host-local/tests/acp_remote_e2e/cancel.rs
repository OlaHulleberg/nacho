use super::*;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::routing::{get, post};
use tokio::sync::{Notify, mpsc};
use tokio::time::{Duration, timeout};

#[derive(Clone)]
struct Probe {
    entered: Arc<Notify>,
    release: Arc<Notify>,
    stopped: mpsc::UnboundedSender<String>,
}

async fn hold_refresh(State(probe): State<Probe>) -> StatusCode {
    probe.entered.notify_one();
    probe.release.notified().await;
    StatusCode::SERVICE_UNAVAILABLE
}

async fn cancel(State(probe): State<Probe>, headers: HeaderMap) -> axum::Json<Value> {
    let id = headers
        .get("x-nacho-turn-id")
        .and_then(|value| value.to_str().ok());
    let _ = probe.stopped.send(id.unwrap_or_default().to_owned());
    axum::Json(json!({"ok":true,"cancelled":true}))
}

async fn configure(kernel: &Kernel, probe: Probe) -> Result<(), Box<dyn Error>> {
    let router = axum::Router::new()
        .route("/v1/versions/check", post(hold_refresh))
        .route(
            "/latest",
            get(|| async { axum::Json(json!({"version":"1.0.0"})) }),
        )
        .route("/v1/sessions/target/cancel", post(cancel))
        .with_state(probe);
    let addr = spawn_router(router).await?;
    let root = format!("http://localhost:{}", addr.port());
    let existing: ListAcpRemoteRes =
        call_json(kernel, services::ACP_REMOTE, "list", &json!({})).await?;
    let cfg = AcpRemoteConfig {
        active_host_id: "http".into(),
        static_http: AcpStaticEndpointConfig {
            endpoint_url: root.clone(),
            bearer_token: "fixture".into(),
            extra_headers: BTreeMap::new(),
        },
        disabled_harnesses: existing.harnesses.into_iter().map(|h| h.id).collect(),
        custom_harnesses: vec![pr4_test_harness(&root)],
        ..Default::default()
    };
    let _: Value = call_json(kernel, services::ACP_REMOTE, "set_config", &cfg).await?;
    kv_put(
        kernel,
        "acp_remote",
        "operation:target",
        json!({"phase":"running","turn_id":7}),
    )
    .await?;
    Ok(())
}

#[tokio::test]
async fn cancellation_reaches_active_turn_while_status_refresh_is_blocked()
-> Result<(), Box<dyn Error>> {
    let (kernel, _) = boot_full_kernel(None).await?;
    let (stopped, mut received) = mpsc::unbounded_channel();
    let probe = Probe {
        entered: Arc::default(),
        release: Arc::default(),
        stopped,
    };
    configure(&kernel, probe.clone()).await?;
    kernel
        .emit(
            "acp_remote.auto_version_check",
            Payload::json(&json!({"force":true}))?,
        )
        .await?;
    timeout(Duration::from_secs(5), probe.entered.notified()).await?;
    let result = timeout(Duration::from_secs(2), async {
        for id in [6, 7] {
            let msg = json!({"session_id":"target","turn_id":id});
            kernel
                .emit(topics::AGENT_CANCEL_REQUESTED, Payload::json(&msg)?)
                .await?;
        }
        Ok::<_, KernelError>(received.recv().await)
    })
    .await;
    probe.release.notify_one();
    assert_eq!(result??.as_deref(), Some("7"));
    Ok(())
}

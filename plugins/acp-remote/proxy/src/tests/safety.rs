use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use nacho_contracts::acp_remote::{AcpHarnessUpdateSpec, AcpProxyAuthStartReq, AcpProxyUpdateReq};

use super::{ProxyState, paste_code_harness};

pub(crate) async fn update(state: &ProxyState, command: &str) -> StatusCode {
    let mut harness = paste_code_harness();
    harness.id = "other-id".into();
    harness.command = command.into();
    harness.update = Some(AcpHarnessUpdateSpec {
        min_major_version: None,
        version_args: vec!["--version".into()],
        latest_source: None,
        update_command: Some("true".into()),
    });
    crate::update_harness(
        State(state.clone()),
        HeaderMap::new(),
        Json(AcpProxyUpdateReq { harness }),
    )
    .await
    .status()
}

#[tokio::test]
async fn login_blocks_only_its_command_between_requests() {
    let state = ProxyState::try_new(None, 300, false).unwrap();
    let harness = paste_code_harness();
    let command = harness.command.clone();
    let attempt = crate::auth::start_auth(
        &state,
        AcpProxyAuthStartReq {
            harness,
            timeout_secs: Some(30),
        },
    )
    .await
    .unwrap();
    assert_eq!(update(&state, &command).await, 409);
    assert_eq!(update(&state, "true").await, 200);
    crate::auth::respond_auth(&state, &attempt.attempt_id, "ok123")
        .await
        .unwrap();
    assert_eq!(update(&state, &command).await, 200);
}

#[tokio::test(start_paused = true)]
async fn drain_holds_for_sixty_seconds() {
    let state = ProxyState::try_new(Some("test".into()), 300, false).unwrap();
    let mut headers = HeaderMap::new();
    headers.insert(header::AUTHORIZATION, "Bearer test".parse().unwrap());
    assert_eq!(
        crate::drain::begin(State(state.clone()), headers)
            .await
            .status(),
        204
    );
    tokio::task::yield_now().await;
    tokio::time::advance(std::time::Duration::from_secs(59)).await;
    tokio::task::yield_now().await;
    assert!(state.admission.try_read().is_err());
    tokio::time::advance(std::time::Duration::from_secs(1)).await;
    tokio::task::yield_now().await;
    assert!(state.admission.try_read().is_ok());
}

#[tokio::test]
async fn authenticated_abort_immediately_reopens_admission() {
    let state = ProxyState::try_new(Some("test".into()), 300, false).unwrap();
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let base = format!("http://localhost:{}/v1", listener.local_addr().unwrap().port());
    let server = tokio::spawn(async move { axum::serve(listener, crate::router(state)).await });
    let client = reqwest::Client::new();
    let post = |path| {
        client
            .post(format!("{base}/{path}"))
            .bearer_auth("test")
            .send()
    };
    let cancel = "sessions/test/cancel";
    assert_eq!(post("drain").await.unwrap().status(), 204);
    assert_eq!(post(cancel).await.unwrap().status(), 503);
    let denied = client
        .post(format!("{base}/drain/abort"))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), 401);
    assert_eq!(post(cancel).await.unwrap().status(), 503);
    assert_eq!(post("drain/abort").await.unwrap().status(), 204);
    assert_eq!(post(cancel).await.unwrap().status(), 200);
    server.abort();
}

#[tokio::test]
async fn cancelled_auth_releases_its_reader_without_waiting_for_the_reaper() {
    let state = ProxyState::try_new(None, 300, false).unwrap();
    let harness = paste_code_harness();
    let command = harness.command.clone();
    let attempt = crate::auth::start_auth(
        &state,
        AcpProxyAuthStartReq {
            harness,
            timeout_secs: Some(30),
        },
    )
    .await
    .unwrap();
    assert_eq!(update(&state, &command).await, 409);
    assert!(crate::auth::cancel_auth(&state, &attempt.attempt_id).await);
    assert_eq!(update(&state, &command).await, 200);
}

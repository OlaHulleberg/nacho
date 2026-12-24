use nacho_contracts::acp_remote::AcpProtocol;
use nacho_contracts::agent::ExternalSteerReq;
use tokio::sync::oneshot;

use super::sample_req;
use crate::state::ProxyState;

#[tokio::test]
async fn steering_requires_auth_and_retries_do_not_inject_twice() {
    use axum::Json;
    use axum::extract::{Path, State};
    use axum::http::{HeaderMap, StatusCode};

    let state = ProxyState::try_new(Some("token".into()), 300, false).unwrap();
    let mut req = sample_req("python3", AcpProtocol::AcpStdio, Default::default());
    req.mcp = None;
    let (cancel, _rx) = oneshot::channel();
    let _reader = state.register_turn(&req, cancel).await;
    let input = ExternalSteerReq {
        answers: None,
        session_id: req.session_id.clone(),
        turn_id: req.turn_id,
        id: "m".into(),
        prompt: "nudge".into(),
        images: vec![],
    };
    let submit = |headers| {
        crate::steering::submit(
            State(state.clone()),
            headers,
            Path(req.session_id.clone()),
            Json(input.clone()),
        )
    };
    let mut inbox = state.take_inbox(&req).await.unwrap();
    assert_eq!(
        submit(HeaderMap::new()).await.status(),
        StatusCode::UNAUTHORIZED
    );
    assert!(inbox.try_recv().is_err());
    let mut headers = HeaderMap::new();
    headers.insert("authorization", "Bearer token".parse().unwrap());
    for _ in 0..2 {
        assert_eq!(submit(headers.clone()).await.status(), StatusCode::OK);
    }
    assert_eq!(inbox.try_recv().unwrap().prompt, "nudge");
    assert!(inbox.try_recv().is_err());
    assert!(
        state
            .cancel_session(&req.session_id, Some(req.turn_id))
            .await
    );
    assert!(!state.steer(input).await);
}

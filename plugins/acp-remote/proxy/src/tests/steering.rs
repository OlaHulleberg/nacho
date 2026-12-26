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

#[tokio::test]
async fn retiring_a_child_with_unconfirmed_input_does_not_fail_an_earlier_result() {
    use nacho_contracts::acp_remote::{AcpHarnessLaunchSpec, AcpJsonlDialect};
    use tokio::sync::mpsc;
    let script = r#"
import sys,json
assert json.loads(next(sys.stdin))['type']=='user'
assert json.loads(next(sys.stdin))['priority']=='next'
print(json.dumps({'type':'result','subtype':'success','result':'original'}),flush=True)
next(sys.stdin)
"#;
    let launch = AcpHarnessLaunchSpec {
        base_args: vec!["-c".into(), script.into()],
        persistent_stdin_args: vec!["--replay-user-messages".into()],
        persistent_stdin_turns: true,
        jsonl_dialect: AcpJsonlDialect::AssistantContentStream,
        ..Default::default()
    };
    let mut req = sample_req("python3", AcpProtocol::CliJsonStream, launch);
    req.mcp = None;
    let state = ProxyState::try_new(None, 300, false).unwrap();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let (cancel, stop) = oneshot::channel();
    let _turn = state.register_turn(&req, cancel).await;
    let input = ExternalSteerReq {
        session_id: req.session_id.clone(),
        turn_id: req.turn_id,
        id: "late".into(),
        answers: None,
        prompt: "extra".into(),
        images: vec![],
    };
    assert!(state.steer(input).await);
    let reply = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        crate::run_harness(&state, &req, &tx, stop),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(reply.answer, "original");
    assert!(reply.stop.is_none(), "{reply:?}");
    let receipts = std::iter::from_fn(|| rx.try_recv().ok())
        .filter(|v| v["type"] == "input_delivery")
        .collect::<Vec<_>>();
    assert_eq!(receipts.len(), 1);
    assert_eq!(receipts[0]["id"], "late");
    assert_eq!(receipts[0]["delivered"], false);
    assert!(state.take_warm_cli(&req.session_id).await.is_none());
}

fn early_input(req: &nacho_contracts::acp_remote::AcpProxyTurnReq, id: &str) -> ExternalSteerReq {
    ExternalSteerReq {
        answers: None,
        session_id: req.session_id.clone(),
        turn_id: req.turn_id,
        id: id.into(),
        prompt: id.into(),
        images: vec![],
    }
}

#[tokio::test]
async fn early_steers_are_bounded_and_drained_once_in_order() {
    let state = ProxyState::try_new(None, 300, false).unwrap();
    let req = sample_req("python3", AcpProtocol::AcpStdio, Default::default());
    for i in 0..16 {
        assert!(state.steer(early_input(&req, &i.to_string())).await);
    }
    assert!(state.steer(early_input(&req, "0")).await);
    assert!(!state.steer(early_input(&req, "overflow")).await);
    let (cancel, _rx) = oneshot::channel();
    let _turn = state.register_turn(&req, cancel).await;
    let mut inbox = state.take_inbox(&req).await.unwrap();
    for i in 0..16 {
        assert_eq!(inbox.try_recv().unwrap().id, i.to_string());
    }
    assert!(state.steer(early_input(&req, "0")).await);
    assert!(inbox.try_recv().is_err());
    state.clear_turn(&req).await;
    assert!(!state.steer(early_input(&req, "late")).await);
}

#[tokio::test]
async fn stopping_or_reaping_discards_early_steers() {
    for stop in [true, false] {
        let state = ProxyState::try_new(None, 300, false).unwrap();
        let req = sample_req("python3", AcpProtocol::AcpStdio, Default::default());
        assert!(state.steer(early_input(&req, "stale")).await);
        if stop {
            state.stop_session(&req.session_id).await;
        } else {
            let mut sessions = state.sessions.lock().await;
            sessions.get_mut(&req.session_id).unwrap().idle_timeout = std::time::Duration::ZERO;
            drop(sessions);
            state.reap_idle().await;
        }
        let (cancel, _rx) = oneshot::channel();
        let _turn = state.register_turn(&req, cancel).await;
        assert!(state.take_inbox(&req).await.unwrap().try_recv().is_err());
    }
}

#[tokio::test(start_paused = true)]
async fn expired_steers_never_reach_a_late_registration() {
    let state = ProxyState::try_new(None, 300, false).unwrap();
    let req = sample_req("python3", AcpProtocol::AcpStdio, Default::default());
    assert!(state.steer(early_input(&req, "expired")).await);
    tokio::time::advance(std::time::Duration::from_secs(11)).await;
    let (cancel, _rx) = oneshot::channel();
    let _turn = state.register_turn(&req, cancel).await;
    assert!(state.take_inbox(&req).await.unwrap().try_recv().is_err());
}

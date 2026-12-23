#![allow(clippy::unwrap_used)]

use super::compact_tests::queue_completions;
use super::*;

#[test]
fn legacy_credentials_are_ignored_and_never_replaced_from_another_endpoint() {
    let mut current = model_config();
    current.api_key = Some("current".into());
    current.base_url = Some("https://other.test".into());
    let host = FakeHost {
        resolved_model: Some(current),
        ..FakeHost::default()
    };
    let mut old = checkpoint(4);
    old.model_config.api_key = Some("legacy".into());
    old.phase = LoopPhase::PendingModel;
    *host.checkpoint.lock().unwrap() = Some(old);
    queue_completions(&host, &["done"]);
    block_on(driver::resume(
        &host,
        ResumeReq {
            session_id: "session".into(),
            step_budget: None,
        },
    ))
    .unwrap();
    assert_eq!(requests(&host)[0].config.api_key, None);
}

#[test]
fn direct_local_execution_refuses_remote_owned_sessions_before_writing() {
    let host = FakeHost::default();
    host.storage.lock().unwrap().insert(
        ("runtime_threads".into(), "session".into()),
        json!("remote"),
    );
    for method in [
        "run_turn",
        "resume",
        "steer",
        "cancel_turn",
        "compact",
        "clear",
    ] {
        let mut input = json!(request(4, None));
        input["content"] = json!("focus");
        let err = block_on(api::dispatch(&host, services::LOOP, method, input)).unwrap_err();
        assert_eq!(err.code, "runtime_unavailable");
        assert!(err.message.contains("remote"));
    }
    assert!(host.checkpoint.lock().unwrap().is_none());
    assert!(requests(&host).is_empty());
    assert!(event_kinds(&host).is_empty());
    host.storage
        .lock()
        .unwrap()
        .insert(("runtime_threads".into(), "session".into()), json!("local"));
    block_on(driver::run_turn(&host, request(4, Some(0)))).unwrap();
    assert!(host.checkpoint.lock().unwrap().is_some());
}

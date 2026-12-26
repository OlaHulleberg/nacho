#![allow(clippy::unwrap_used)]

use super::*;

pub(super) fn request_pause(host: &FakeHost) {
    block_on(api::dispatch(
        host,
        services::LOOP,
        "pause_for_update",
        json!({"session_id":"session","update_id":"install"}),
    ))
    .unwrap();
}

pub(super) fn seed_inputs(host: &FakeHost) {
    let mut kv = host.storage.lock().unwrap();
    kv.insert(
        ("loop_inbox".into(), "session".into()),
        json!([{"content":"steer"}]),
    );
    kv.insert(
        ("loop_followups".into(), "session".into()),
        json!({"paused":false,"items":[{"mode":"queue","id":"f","content":"later"}]}),
    );
}

pub(super) fn check_pause(host: &FakeHost, external: bool) {
    let events = host.events.lock().unwrap();
    assert!(events.iter().any(|(k, v)| k == "agent_activity"
        && v["kind"] == "notice"
        && v["data"]["severity"] == "info"
        && v["data"]["message"] == "Paused for runtime update — resuming automatically."));
    assert!(!events.iter().any(|(k, _)| k == "cancelled" || k == "error"));
    let kv = host.storage.lock().unwrap();
    let status = &kv[&("loop_status".into(), "session".into())];
    assert_eq!(status["running"], false);
    assert_eq!(status["paused_for_update"], true);
    assert_eq!(status["external"] == true, external);
    assert_eq!(
        kv[&("loop_pause".into(), "session".into())]["update_id"],
        "install"
    );
}

pub(super) fn check_inputs(host: &FakeHost) {
    let kv = host.storage.lock().unwrap();
    let inbox = &kv[&("loop_inbox".into(), "session".into())];
    assert_eq!(inbox[0]["content"], "steer");
    let followups = &kv[&("loop_followups".into(), "session".into())];
    assert_eq!(followups["items"][0]["content"], "later");
    assert_eq!(followups["paused"], false);
}

pub(super) fn resume(host: &impl Host) -> TurnRes {
    block_on(driver::resume(
        host,
        ResumeReq {
            session_id: "session".into(),
            step_budget: None,
        },
    ))
    .unwrap()
}

#[test]
fn native_pause_preserves_inputs() {
    let host = FakeHost::default();
    seed_inputs(&host);
    request_pause(&host);
    block_on(driver::run_turn(&host, request(5, None))).unwrap();
    check_pause(&host, false);
    check_inputs(&host);
}

#[test]
fn native_pause_after_exec_preserves_pending_model() {
    let host = FakeHost::default();
    host.pause_in_exec.store(true, Ordering::Relaxed);
    host.completions.lock().unwrap().extend([
        response("", vec![tool_call("x", r#"{"code":"x"}"#)]),
        response("done", vec![]),
    ]);
    host.execs.lock().unwrap().push_back(CodeModeRunRes {
        stdout: "saved".into(),
        stderr: String::new(),
        exit_code: 0,
        files_modified: vec![],
        files_deleted: vec![],
        backend_used: "test".into(),
        pending: None,
    });
    let first = block_on(driver::run_turn(&host, request(5, None))).unwrap();
    assert_eq!(first.phase, LoopPhase::PendingModel);
    let checkpoint = block_on(store::load(&host, "session")).unwrap().unwrap();
    assert_eq!(checkpoint.phase, LoopPhase::PendingModel);
    assert_eq!(checkpoint.messages.last().unwrap().role, "tool");
    check_pause(&host, false);
    assert!(matches!(resume(&host).phase, LoopPhase::Completed { .. }));
    assert!(!block_on(store::is_pause_requested(&host, "session")).unwrap());
    assert_eq!(
        event_kinds(&host)
            .iter()
            .filter(|k| *k == "user_message")
            .count(),
        1
    );
}

#[test]
fn cancel_turn_clears_pause_and_finalizes_paused_checkpoint() {
    let host = FakeHost::default();
    block_on(store::pause_for_update(&host, "session", "install".into())).unwrap();
    let paused = block_on(driver::run_turn(&host, request(4, None))).unwrap();
    assert_eq!(paused.phase, LoopPhase::PendingModel);
    block_on(api::dispatch(
        &host,
        services::LOOP,
        "cancel_turn",
        json!({"session_id":"session"}),
    ))
    .unwrap();
    assert!(!block_on(store::is_pause_requested(&host, "session")).unwrap());
    assert!(!block_on(store::paused(&host, "session")));
    assert!(matches!(resume(&host).phase, LoopPhase::Completed { .. }));
    assert!(requests(&host).is_empty());
}

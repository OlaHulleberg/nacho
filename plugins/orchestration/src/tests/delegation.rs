use super::*;
use crate::{store, tasks, tools};
use nacho_contracts::orchestration::WorkState;

#[test]
fn only_wait_thread_offers_waiting() {
    let defs = tools::tool_defs();
    for name in ["delegate_task", "launch_thread", "send_to_thread"] {
        let def = defs.iter().find(|def| def.name == name).unwrap();
        let args = &def.parameters["properties"];
        assert!(args.get("mode").is_none() && args.get("wait").is_none());
    }
    assert!(defs.iter().any(|def| def.name == "wait_thread"));
}

#[test]
fn legacy_wait_mode_still_spawns_and_wakes_an_idle_parent() {
    let host = FakeHost::with_executor();
    let result = invoke(
        &host,
        "idle",
        "delegate_task",
        json!({"task":"Review", "mode":"wait", "provider_id":"mock"}),
    );
    let task = &result["task"];
    assert_eq!(task["work_state"], "working");
    assert_eq!(task["delivered"], false);
    assert!(task["summary"].is_null());
    assert!(host.run_turns.lock().unwrap().is_empty());
    assert_eq!(host.spawn_calls.lock().unwrap().len(), 1);
    flush(&host);
    let turns = host.run_turns.lock().unwrap();
    assert_eq!(turns.len(), 2);
    assert_eq!(turns[0].session_id, task["child_session_id"]);
    assert_eq!(turns[1].session_id, "idle");
    assert!(turns[1].prompt.contains("Handled: Review"));
}

#[test]
fn only_a_settled_parent_wait_consumes_the_child_notification() {
    let host = FakeHost::with_executor();
    host.running_sessions.lock().unwrap().push("busy".into());
    let result = invoke(&host, "busy", "delegate_task", json!({"task":"Design"}));
    let child = &result["task"]["child_session_id"];
    let wait = |caller| {
        invoke(
            &host,
            caller,
            "wait_thread",
            json!({"thread_id": child, "timeout_ms": 1}),
        )
    };
    assert_eq!(wait("busy")["settled"], false);
    flush(&host);
    assert_eq!(host.run_turns.lock().unwrap().len(), 1);
    assert_eq!(wait("other")["settled"], true);
    assert_eq!(
        run(store::load_pending_wakeups(&host, "busy"))
            .unwrap()
            .len(),
        1
    );
    let waited = wait("busy");
    assert_eq!(waited["settled"], true);
    assert_eq!(waited["summary"], "Handled: Design");
    assert!(
        run(store::load_pending_wakeups(&host, "busy"))
            .unwrap()
            .is_empty()
    );
    host.running_sessions.lock().unwrap().clear();
    run(tasks::on_session_done(&host, "busy"));
    flush(&host);
    assert_eq!(host.run_turns.lock().unwrap().len(), 1);
}

#[test]
fn missing_or_rejecting_executor_never_runs_a_child_inline() {
    for enabled in [false, true] {
        let host = FakeHost::default();
        *host.spawn_enabled.lock().unwrap() = enabled;
        *host.reject_spawn.lock().unwrap() = true;
        let error = run(api::dispatch(
            &host,
            services::ORCHESTRATION,
            "delegate_task",
            json!({"parent_session_id":"root", "task":"Work", "mode":"wait"}),
        ))
        .unwrap_err();
        assert!(host.run_turns.lock().unwrap().is_empty());
        let tasks = run(store::list_tasks(&host)).unwrap();
        if enabled {
            assert_eq!(error.code, "spawn_failed");
            assert_eq!(tasks.len(), 1);
            assert_eq!(tasks[0].work_state, WorkState::Failed);
            assert!(tasks[0].delivered);
        } else {
            assert_eq!(error.code, "spawn_unavailable");
            assert!(tasks.is_empty());
            assert!(host.sessions.lock().unwrap().is_empty());
        }
    }
}

#[test]
fn explicit_wait_covers_a_queued_launch_and_mailbox_wake() {
    let host = FakeHost::with_executor();
    let launched = invoke(
        &host,
        "root",
        "launch_thread",
        json!({"title":"Plan", "message":"Go", "mode":"wait"}),
    );
    let id = &launched["session"]["id"];
    let wait = || {
        invoke(
            &host,
            "root",
            "wait_thread",
            json!({"thread_id":id,"timeout_ms":1}),
        )
    };
    assert_eq!(wait()["settled"], false);
    assert!(host.run_turns.lock().unwrap().is_empty());
    flush(&host);
    assert_eq!(wait()["summary"], "Handled: Go");
    invoke(
        &host,
        "root",
        "send_to_thread",
        json!({"thread_id":id,"message":"Update","wait":true}),
    );
    assert_eq!(wait()["settled"], false);
    assert_eq!(host.run_turns.lock().unwrap().len(), 1);
    flush(&host);
    assert_eq!(wait()["settled"], true);
    assert_eq!(host.run_turns.lock().unwrap().len(), 2);
}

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
fn alarm_deadlines_do_not_replay_a_slow_parent_turn() {
    use std::task::{Context, Waker};

    let host = FakeHost::with_executor();
    let parent = "alarm";
    host.running_sessions.lock().unwrap().push(parent.into());
    for task in ["Design", "Review"] {
        invoke(&host, parent, "delegate_task", json!({"task": task}));
    }
    flush(&host);
    host.running_sessions.lock().unwrap().clear();

    let mut cx = Context::from_waker(Waker::noop());
    for _ in 0..2 {
        let mut alarm = Box::pin(tasks::recover_pending(&host));
        let result = alarm.as_mut().poll(&mut cx);
        assert!(matches!(result, std::task::Poll::Ready(Ok(_))));
    }
    assert_eq!(host.run_turns.lock().unwrap().len(), 2);
    flush(&host);
    let turns = host.run_turns.lock().unwrap();
    assert_eq!(turns.len(), 3);
    assert_eq!(turns[2].session_id, parent);
    assert!(turns[2].prompt.contains("Handled: Design"));
    assert!(turns[2].prompt.contains("Handled: Review"));
    drop(turns);
    assert!(run(store::list_pending_parents(&host)).unwrap().is_empty());
    assert_eq!(
        run(tasks::recover_pending(&host)).unwrap()["wakeups_retried"],
        0
    );
}

#[test]
fn rejected_recovery_preserves_results_and_queued_recovery_rechecks_delivery() {
    let host = FakeHost::with_executor();
    let parent = "recovery-retry";
    host.running_sessions.lock().unwrap().push(parent.into());
    let result = invoke(&host, parent, "delegate_task", json!({"task": "Review"}));
    flush(&host);
    host.running_sessions.lock().unwrap().clear();

    let recover = || run(tasks::recover_pending(&host)).unwrap()["wakeups_retried"].clone();
    *host.reject_spawn.lock().unwrap() = true;
    assert_eq!(recover(), 0);
    assert_eq!(run(store::list_pending_parents(&host)).unwrap(), [parent]);
    *host.reject_spawn.lock().unwrap() = false;
    assert_eq!(recover(), 1);
    invoke(
        &host,
        parent,
        "task_status",
        json!({"task_id": result["task"]["task_id"]}),
    );
    flush(&host);
    assert_eq!(host.run_turns.lock().unwrap().len(), 1);
    assert_eq!(recover(), 0);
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

fn model_notices(host: &FakeHost, parent: &str) -> Value {
    run(crate::mailbox::add_notice(
        host,
        json!({"session_id":parent,"notices":["existing"]}),
    ))
    .unwrap()["notices"]
        .clone()
}

fn check_sibling_notice(host: &FakeHost, parent: &str, first: &Value, second: &Value) {
    let notices = model_notices(host, parent);
    assert_eq!(notices[0], "existing");
    let text = notices[1].as_str().unwrap();
    for task in [&first["task"], &second["task"]] {
        assert!(text.contains(task["task_id"].as_str().unwrap()));
        assert!(text.contains(task["child_session_id"].as_str().unwrap()));
    }
    assert!(text.contains("completed") && text.contains("failed") && text.contains("task_status"));
    assert!(!text.contains("private result"));
    assert_eq!(model_notices(host, parent), json!(["existing"]));
}

#[test]
fn live_reminder_batches_siblings_and_only_parent_reads_cancel_the_fallback() {
    let host = FakeHost::with_executor();
    let parent = "live";
    host.running_sessions.lock().unwrap().push(parent.into());
    let first = invoke(
        &host,
        parent,
        "delegate_task",
        json!({"task":"private result"}),
    );
    let second = invoke(&host, parent, "delegate_task", json!({"task":"Review"}));
    let failed_child = second["task"]["child_session_id"].as_str().unwrap();
    host.provider_fail_sessions
        .lock()
        .unwrap()
        .insert(failed_child.into());
    assert_eq!(model_notices(&host, parent), json!(["existing"]));
    flush(&host);
    let events = host.events.lock().unwrap()[parent].clone();
    assert_eq!(events[2].payload["work_state"], "result_available");
    assert_eq!(events[3].payload["work_state"], "failed");
    assert_eq!(model_notices(&host, "other"), json!(["existing"]));
    check_sibling_notice(&host, parent, &first, &second);
    let args = json!({"task_id":first["task"]["task_id"]});
    invoke(&host, "other", "task_status", args);
    assert_eq!(
        run(store::load_pending_wakeups(&host, parent))
            .unwrap()
            .len(),
        2
    );
    let read = invoke(
        &host,
        parent,
        "task_status",
        json!({"task_id":first["task"]["child_session_id"]}),
    );
    assert_eq!(read["task"]["summary"], "Handled: private result");
    run(tasks::on_session_done(&host, parent));
    flush(&host);
    host.running_sessions.lock().unwrap().clear();
    flush(&host);
    let turns = host.run_turns.lock().unwrap();
    assert_eq!(turns.len(), 3);
    assert!(turns[2].prompt.contains("Provider request failed"));
    assert!(!turns[2].prompt.contains("private result"));
    assert!(
        run(store::load_pending_wakeups(&host, parent))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn stale_receipts_do_not_clear_followup_results() {
    let host = FakeHost::with_executor();
    let parent = "followup";
    host.running_sessions.lock().unwrap().push(parent.into());
    let result = invoke(&host, parent, "delegate_task", json!({"task":"First"}));
    let child = result["task"]["child_session_id"].as_str().unwrap();
    flush(&host);
    let previous = run(store::find_by_child_session(&host, child))
        .unwrap()
        .unwrap();
    let entries = run(store::load_pending_wakeups(&host, parent)).unwrap();
    assert!(
        model_notices(&host, parent)[1]
            .as_str()
            .unwrap()
            .contains("completed")
    );
    assert!(!run(store::set_reminded(&host, &entries[0], true)));
    run(tasks::sync_task_on_turn_start(&host, child)).unwrap();
    run(tasks::sync_task_on_session_done(
        &host,
        child,
        &json!({"answer":"Second"}),
    ));
    run(tasks::acknowledge_result(&host, parent, &previous));
    assert!(
        model_notices(&host, parent)[1]
            .as_str()
            .unwrap()
            .contains("completed")
    );
    let result = invoke(&host, parent, "wait_thread", json!({"thread_id":child}));
    assert_eq!(result["summary"], "Second");
    assert!(
        run(store::load_pending_wakeups(&host, parent))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn cancellation_is_visible_without_waking_or_restarting_the_parent() {
    let host = FakeHost::with_executor();
    let parent = "cancelled";
    let task = invoke(&host, parent, "delegate_task", json!({"task":"Stop"}));
    let args = json!({"task_id":task["task"]["task_id"]});
    let _: Value = call_orch(&host, "task_cancel", args);
    run(tasks::on_session_done(&host, parent));
    flush(&host);
    assert!(host.run_turns.lock().unwrap().is_empty());
    assert!(
        model_notices(&host, parent)[1]
            .as_str()
            .unwrap()
            .contains("cancelled")
    );
    assert_eq!(model_notices(&host, parent), json!(["existing"]));
}

#[test]
fn rejected_wake_releases_the_live_reminder_and_read_prevents_a_retry() {
    let host = FakeHost::with_executor();
    let parent = "admission-race";
    host.fail_sessions.lock().unwrap().insert(parent.into());
    let result = invoke(&host, parent, "delegate_task", json!({"task":"Review"}));
    flush(&host);
    assert_eq!(host.run_turns.lock().unwrap().len(), 2);
    host.fail_sessions.lock().unwrap().clear();
    let notice = model_notices(&host, parent);
    assert!(notice[1].as_str().unwrap().contains("completed"));
    invoke(
        &host,
        parent,
        "task_status",
        json!({"task_id":result["task"]["task_id"]}),
    );
    flush(&host);
    assert_eq!(host.run_turns.lock().unwrap().len(), 2);
    assert_eq!(model_notices(&host, parent), json!(["existing"]));
}

#[test]
fn legacy_pending_entries_and_tasks_are_acknowledged_without_rewriting_the_record() {
    let host = FakeHost::with_executor();
    let parent = "legacy";
    host.running_sessions.lock().unwrap().push(parent.into());
    let result = invoke(&host, parent, "delegate_task", json!({"task":"Review"}));
    flush(&host);
    let id = result["task"]["task_id"].as_str().unwrap();
    let mut kv = host.kv.lock().unwrap();
    let raw = kv
        .get_mut(&("orchestration_tasks".into(), id.into()))
        .unwrap();
    raw.as_object_mut().unwrap().remove("isolation");
    raw["extension"] = json!(42);
    let revision = raw["updated_seq"].as_u64().unwrap();
    kv.retain(|(ns, _), _| ns != "orchestration_pending");
    kv.insert(
        (
            "orchestration_pending".into(),
            format!("pending_wakeups:{parent}:{id}"),
        ),
        json!({"task_id":id, "updated_seq":revision}),
    );
    drop(kv);
    assert!(
        model_notices(&host, parent)[1]
            .as_str()
            .unwrap()
            .contains(id)
    );
    invoke(&host, parent, "task_status", json!({"task_id":id}));
    assert!(
        run(store::load_pending_wakeups(&host, parent))
            .unwrap()
            .is_empty()
    );
    let kv = host.kv.lock().unwrap();
    let raw = &kv[&("orchestration_tasks".into(), id.into())];
    assert_eq!(raw["delivered"], true);
    assert_eq!(raw["extension"], 42);
}

#[test]
fn cancelling_a_subtree_never_enqueues_mail_for_its_cancelled_parent() {
    let host = FakeHost::with_executor();
    let task = invoke(&host, "tree", "delegate_task", json!({"task":"Parent"}));
    let child = task["task"]["child_session_id"].as_str().unwrap();
    invoke(&host, child, "delegate_task", json!({"task":"Child"}));
    let result = invoke(
        &host,
        "tree",
        "task_cancel",
        json!({"task_id":task["task"]["task_id"]}),
    );
    assert_eq!(result["cancelled_descendants"], 1);
    flush(&host);
    assert!(run(store::list_pending_parents(&host)).unwrap().is_empty());
    assert!(host.run_turns.lock().unwrap().is_empty());
}

#[test]
fn non_busy_parent_wake_failure_rearms_delivery() {
    let host = FakeHost::with_executor();
    let parent = "crash-parent";
    host.provider_fail_sessions
        .lock()
        .unwrap()
        .insert(parent.into());
    let first = invoke(&host, parent, "delegate_task", json!({"task":"Work"}));
    flush(&host);
    let task_id = first["task"]["task_id"].as_str().unwrap();
    let stored = run(store::load_task(&host, task_id)).unwrap().unwrap();
    assert!(!stored.delivered);
    assert_eq!(
        run(store::load_pending_wakeups(&host, parent))
            .unwrap()
            .len(),
        1
    );
    host.provider_fail_sessions.lock().unwrap().clear();
    assert_eq!(
        run(tasks::recover_pending(&host)).unwrap()["wakeups_retried"],
        1
    );
    flush(&host);
    assert!(
        run(store::load_task(&host, task_id))
            .unwrap()
            .unwrap()
            .delivered
    );
    let busy_parent = "busy-parent";
    host.fail_sessions
        .lock()
        .unwrap()
        .insert(busy_parent.into());
    let second = invoke(&host, busy_parent, "delegate_task", json!({"task":"Retry"}));
    flush(&host);
    let busy_id = second["task"]["task_id"].as_str().unwrap();
    let busy_task = run(store::load_task(&host, busy_id)).unwrap().unwrap();
    assert!(!busy_task.delivered);
    assert_eq!(
        run(store::load_pending_wakeups(&host, busy_parent))
            .unwrap()
            .len(),
        1
    );
    host.fail_sessions.lock().unwrap().clear();
    assert_eq!(
        run(tasks::recover_pending(&host)).unwrap()["wakeups_retried"],
        1
    );
    flush(&host);
    let delivered = run(store::load_task(&host, busy_id)).unwrap().unwrap();
    assert!(delivered.delivered);
    assert!(
        run(store::load_pending_wakeups(&host, busy_parent))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn read_thread_redacts_large_inline_base64_payloads() {
    let host = FakeHost::with_executor();
    host.insert_session(SessionMeta {
        id: "media-thread".into(),
        title: "Screenshots".into(),
        title_source: Default::default(),
        parent_session_id: None,
        forked_from_seq: None,
        kind: SessionKind::Thread,
        archived: false,
        created_at_ms: 0,
        updated_at_ms: 0,
    });
    let big = "A".repeat(2048);
    let small = "tiny-base64";
    host.append_event(json!({
        "session_id": "media-thread",
        "kind": "tool_result",
        "payload": {
            "content": "screenshot captured",
            "data_base64": big,
            "nested": [{ "bytes_base64": "B".repeat(2048), "small": { "data_base64": small } }]
        }
    }));
    let res = run(crate::threads::read_thread(
        &host,
        ReadThreadReq {
            thread_id: "media-thread".into(),
            after_seq: Some(0),
            limit: Some(10),
            ..Default::default()
        },
    ))
    .unwrap();
    let payload = &res.events[0].payload;
    assert_eq!(payload["content"], "screenshot captured");
    assert_eq!(payload["data_base64"], "[omitted data_base64: 2048 bytes]");
    assert_eq!(
        payload["nested"][0]["bytes_base64"],
        "[omitted bytes_base64: 2048 bytes]"
    );
    assert_eq!(payload["nested"][0]["small"]["data_base64"], small);
}

#[test]
fn latest_summary_requests_bounded_tail_and_local_turn_hook_is_used() {
    let host = FakeHost::with_executor();
    *host.use_local_turn.lock().unwrap() = true;
    let launched = invoke(
        &host,
        "root",
        "launch_thread",
        json!({"title":"Local","message":"Ping"}),
    );
    let session_id = launched["session"]["id"].as_str().unwrap();
    flush(&host);
    assert_eq!(host.local_turns.lock().unwrap().len(), 1);
    assert_eq!(host.local_turns.lock().unwrap()[0].session_id, session_id);
    let summary = run(crate::runtime::latest_summary(&host, session_id));
    assert_eq!(summary.as_deref(), Some("Handled: Ping"));
    let reqs = host.get_events_requests.lock().unwrap();
    let last = reqs.last().unwrap();
    assert_eq!(last["limit"], 64);
    assert_eq!(last["before_seq"], i64::MAX as u64);
}

#[test]
fn task_lists_follow_creation_even_when_start_and_status_change() {
    let host = FakeHost::with_executor();
    let mut first: nacho_contracts::orchestration::DelegatedTask = serde_json::from_value(json!({
        "task_id":"z","child_session_id":"one","parent_session_id":"root","role":"general",
        "task":"Review","title":"Review","depth":1,"work_state":"working","created_seq":1,"updated_seq":1
    })).unwrap();
    let mut second = first.clone();
    second.task_id = "a".into();
    second.child_session_id = "two".into();
    second.created_seq = 2;
    second.updated_seq = 2;
    second.started_at_ms = Some(20);
    run(store::save_task(&host, &second)).unwrap();
    for start in [None, Some(30)] {
        first.started_at_ms = start;
        if start.is_some() {
            first.work_state = WorkState::ResultAvailable;
            first.updated_seq = 3;
        }
        run(store::save_task(&host, &first)).unwrap();
        let stored = run(store::list_tasks(&host)).unwrap();
        let views = run(tasks::list_task_views(&host, Default::default())).unwrap();
        assert_eq!(
            stored
                .iter()
                .map(|t| t.task_id.as_str())
                .collect::<Vec<_>>(),
            ["z", "a"]
        );
        assert_eq!(
            views.tasks,
            [tasks::task_view(&first), tasks::task_view(&second)]
        );
        assert_eq!(views.tasks[0].created_seq, 1);
    }
}

#[test]
fn task_views_carry_context_and_accept_older_payloads() {
    let task: nacho_contracts::orchestration::DelegatedTask = serde_json::from_value(json!({
        "task_id":"z","child_session_id":"one","parent_session_id":"root","role":"review",
        "task":format!("Check\n\n{}", "x".repeat(500)),"title":"Review","depth":1,
        "work_state":"working","created_seq":1,"updated_seq":1,"isolation":"worktree",
        "runtime_id":"local","permission_mode":"auto","worktree_branch":"task/z",
        "worktree_path":"/trees/z"
    }))
    .unwrap();
    let view = tasks::task_view(&task);
    let wire = serde_json::to_value(&view).unwrap();
    for (key, value) in [
        ("role", "review"),
        ("isolation", "worktree"),
        ("runtime_id", "local"),
        ("permission_mode", "auto"),
        ("worktree_branch", "task/z"),
        ("worktree_path", "/trees/z"),
    ] {
        assert_eq!(wire[key], value);
    }
    let excerpt = wire["task"].as_str().unwrap();
    assert!(excerpt.starts_with("Check x") && excerpt.ends_with('…'));
    assert_eq!(
        serde_json::from_value::<nacho_contracts::orchestration::TaskView>(wire).unwrap(),
        view
    );
    let older: nacho_contracts::orchestration::TaskView = serde_json::from_value(json!({
        "task_id":"z","child_session_id":"one","parent_session_id":"root","title":"Review",
        "work_state":"working"
    }))
    .unwrap();
    assert_eq!(older.context, Default::default());
}

fn checkpoint(host: &FakeHost, child: &str, phase: Value) {
    host.checkpoints.lock().unwrap().insert(
        child.into(),
        json!({
        "session_id":child,"turn_id":1,"step":1,"max_steps":8,"messages":[],
        "model_config":{"provider":"mock","model":"mock-model"},"phase":phase
        }),
    );
}

fn stuck(host: &FakeHost, parent: &str) -> (String, String) {
    let task = invoke(
        host,
        parent,
        "delegate_task",
        json!({"task":"Review","provider_id":"mock"}),
    );
    host.spawn_calls.lock().unwrap().clear();
    let id = task["task"]["task_id"].as_str().unwrap();
    let child = task["task"]["child_session_id"].as_str().unwrap();
    checkpoint(
        host,
        child,
        json!({"phase":"completed","answer":"Recovered"}),
    );
    for key in ["executing", "exec_claim"] {
        host.kv.lock().unwrap().insert(
            ("orchestration_meta".into(), format!("{key}:{id}")),
            json!(true),
        );
    }
    (id.into(), child.into())
}

fn status(host: &FakeHost, id: &str) -> Value {
    call_orch(host, "task_status", json!({"task_id":id}))
}

#[test]
fn recovered_completion_settles_stale_executing_task() {
    let host = FakeHost::with_executor();
    let (id, child) = stuck(&host, "old-execution");
    let done = || {
        run(tasks::sync_task_on_session_done(
            &host,
            &child,
            &json!({"turn_id":1,"answer":"fallback"}),
        ))
    };
    done();
    let task = status(&host, &id);
    assert_eq!(task["task"]["summary"], "Recovered");
    assert!(!run(store::is_task_executing(&host, &id)).unwrap());
    done();
    assert_eq!(task, status(&host, &id));
    assert_eq!(host.spawn_calls.lock().unwrap().len(), 1);
}

#[test]
fn reconcile_heals_legacy_stuck_task_on_status_and_list() {
    let host = FakeHost::with_executor();
    let (id, _) = stuck(&host, "legacy-status");
    assert_eq!(status(&host, &id)["task"]["work_state"], "result_available");
    let (other, _) = stuck(&host, "legacy-list");
    let list: Value = call_orch(&host, "list_task_views", json!({}));
    assert!(
        list["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["task_id"] == other && t["work_state"] == "result_available")
    );
}

#[test]
fn reconcile_skips_running_child_and_pending_approval() {
    let host = FakeHost::with_executor();
    let (id, child) = stuck(&host, "approval");
    host.running_sessions.lock().unwrap().push(child.clone());
    assert_eq!(status(&host, &id)["task"]["work_state"], "working");
    host.running_sessions.lock().unwrap().clear();
    checkpoint(
        &host,
        &child,
        json!({"phase":"pending_approval","call_id":"a","request_id":"b"}),
    );
    run(tasks::recover_pending(&host)).unwrap();
    assert_eq!(status(&host, &id)["task"]["work_state"], "working");
    assert!(host.spawn_calls.lock().unwrap().is_empty());
}

#[test]
fn stale_claim_resumes_nonterminal_checkpoint_without_duplicate_prompt() {
    let host = FakeHost::with_executor();
    let (id, child) = stuck(&host, "resume");
    checkpoint(&host, &child, json!({"phase":"pending_model"}));
    host.running_sessions.lock().unwrap().push("resume".into());
    run(tasks::recover_pending(&host)).unwrap();
    flush(&host);
    assert_eq!(*host.resumes.lock().unwrap(), [child]);
    assert!(host.run_turns.lock().unwrap().is_empty());
    assert_eq!(status(&host, &id)["task"]["summary"], "Resumed");
}

#[test]
fn late_completion_from_old_turn_is_ignored_after_followup_start() {
    let host = FakeHost::with_executor();
    let (id, child) = stuck(&host, "late");
    status(&host, &id);
    run(tasks::sync_task_on_turn_start(&host, &child)).unwrap();
    run(tasks::sync_task_on_session_done(
        &host,
        &child,
        &json!({"turn_id":1,"answer":"stale"}),
    ));
    assert_eq!(status(&host, &id)["task"]["work_state"], "working");
}

#[test]
fn followup_to_previously_stuck_subagent_reconciles_then_runs() {
    let host = FakeHost::with_executor();
    let (id, child) = stuck(&host, "new-work");
    host.running_sessions
        .lock()
        .unwrap()
        .push("new-work".into());
    invoke(
        &host,
        "new-work",
        "send_to_thread",
        json!({"thread_id":child,"message":"More"}),
    );
    assert_eq!(status(&host, &id)["task"]["summary"], "Recovered");
    flush(&host);
    assert_eq!(host.run_turns.lock().unwrap()[0].session_id, child);
    assert_ne!(status(&host, &id)["task"]["summary"], "Recovered");
    assert_eq!(status(&host, &id)["task"]["work_state"], "result_available");
}

#[test]
fn lost_mailbox_wake_is_rearmed_by_reconcile() {
    let host = FakeHost::with_executor();
    let (id, child) = stuck(&host, "lost-mail");
    invoke(
        &host,
        "lost-mail",
        "send_to_thread",
        json!({"thread_id":child,"message":"More"}),
    );
    host.spawn_calls.lock().unwrap().clear();
    run(crate::mailbox::claim_wake(&host, &child))
        .unwrap()
        .unwrap();
    host.kv
        .lock()
        .unwrap()
        .get_mut(&("orchestration_mailbox".into(), child.clone()))
        .unwrap()["claimed_at_ms"] = json!(1);
    run(tasks::recover_pending(&host)).unwrap();
    assert!(run(crate::mailbox::wake_pending(&host, &child)).unwrap());
    assert!(host.has_scheduled_turn(&child));
    assert_eq!(status(&host, &id)["task"]["summary"], "Recovered");
}

#[test]
fn settled_undelivered_task_repairs_missing_outbox_entry() {
    let host = FakeHost::with_executor();
    let (id, _) = stuck(&host, "repair");
    status(&host, &id);
    host.kv
        .lock()
        .unwrap()
        .retain(|(ns, _), _| ns != "orchestration_pending");
    run(tasks::recover_pending(&host)).unwrap();
    assert_eq!(
        run(store::load_pending_wakeups(&host, "repair"))
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn completion_notice_counts_only_live_siblings() {
    let host = FakeHost::with_executor();
    let (id, _) = stuck(&host, "siblings");
    stuck(&host, "siblings");
    let (_, child) = stuck(&host, "siblings");
    host.running_sessions.lock().unwrap().push(child);
    status(&host, &id);
    run(tasks::try_wake_parent(&host, "siblings"));
    assert!(
        host.run_turns.lock().unwrap()[0]
            .prompt
            .contains("1 other delegated")
    );
}

#[test]
fn waiting_for_children_parent_settles_after_last_child_reconcile() {
    let host = FakeHost::with_executor();
    let (id, child) = stuck(&host, "nested");
    stuck(&host, &child);
    run(tasks::sync_task_on_session_done(
        &host,
        &child,
        &json!({"turn_id":1}),
    ));
    assert_eq!(
        run(store::load_task(&host, &id))
            .unwrap()
            .unwrap()
            .work_state,
        WorkState::WaitingForChildren
    );
    assert_eq!(status(&host, &id)["task"]["work_state"], "result_available");
    assert_eq!(
        run(store::load_pending_wakeups(&host, "nested"))
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn timer_retries_are_coalesced_detached_and_back_off() {
    let host = FakeHost::with_executor();
    let (id, _) = stuck(&host, "timers");
    status(&host, &id);
    status(&host, &id);
    let wake = || {
        host.timers
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r["topic"] == tasks::timers::WAKE)
            .cloned()
            .collect::<Vec<_>>()
    };
    assert_eq!(wake().len(), 1);
    for (attempt, delay) in [250, 1000, 5000, 15000, 30000, 30000]
        .into_iter()
        .enumerate()
    {
        let timer = &wake()[attempt];
        assert_eq!(timer["delay_ms"], delay);
        run(tasks::timers::handle(
            &host,
            tasks::timers::WAKE,
            &timer["payload"],
        ));
        assert!(host.run_turns.lock().unwrap().is_empty());
    }
    flush(&host);
    assert_eq!(host.run_turns.lock().unwrap().len(), 1);
}

#[test]
fn interrupted_followup_restores_the_prior_result_after_grace() {
    let host = FakeHost::with_executor();
    let (id, child) = stuck(&host, "interrupted");
    status(&host, &id);
    run(tasks::sync_task_on_turn_start(&host, &child)).unwrap();
    assert_eq!(status(&host, &id)["task"]["work_state"], "working");
    for prefix in ["exec_claim", "exec_lease"] {
        host.kv
            .lock()
            .unwrap()
            .get_mut(&("orchestration_meta".into(), format!("{prefix}:{id}")))
            .unwrap()["started_at_ms"] = json!(1);
    }
    let restored = status(&host, &id);
    assert_eq!(restored["task"]["summary"], "Recovered");
    assert_eq!(restored["task"]["delivered"], false);
    assert!(host.run_turns.lock().unwrap().is_empty());
}

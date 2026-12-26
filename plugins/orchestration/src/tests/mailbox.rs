use super::*;

fn recipient() -> FakeHost {
    let host = FakeHost::with_executor();
    host.handle_session("create_session", json!({"id":"recipient"}))
        .unwrap();
    host
}

fn send(host: &FakeHost, sender: &str, body: &str, mode: &str) {
    let result = invoke(
        host,
        sender,
        "send_to_thread",
        json!({
            "thread_id": "recipient", "message": body, "mode": mode, "wait": true,
            "agent": {"session_id": "forged"}
        }),
    );
    assert_eq!(result["dispatched"], true);
}

fn read(host: &FakeHost) -> Value {
    invoke(host, "recipient", "read_mailbox", json!({}))["messages"].clone()
}

fn finish_turn(host: &FakeHost) {
    run(crate::tasks::on_session_done(host, "recipient"));
    flush(host);
}

#[test]
fn running_agent_stays_in_control_and_only_the_recipient_can_drain_its_mail() {
    let host = recipient();
    host.running_sessions.lock().unwrap().push("recipient".into());
    for mode in ["auto", "queue", "restart"] {
        send(&host, mode, &format!("private {mode}"), mode);
    }
    assert!(host.cancelled.lock().unwrap().is_empty());
    assert!(host.run_turns.lock().unwrap().is_empty());
    assert!(host.spawn_calls.lock().unwrap().is_empty());
    assert!(host.resolve_requests.lock().unwrap().is_empty());
    let spoof = invoke(&host, "other", "read_mailbox", json!({"session_id":"recipient"}));
    assert_eq!(spoof["messages"], json!([]));
    let notice = run(crate::mailbox::notice(&host, "recipient")).unwrap();
    assert!(notice.contains("3 unread messages") && notice.contains("read_mailbox"));
    assert!(!notice.contains("private"));
    let messages = read(&host);
    for (index, mode) in ["auto", "queue", "restart"].iter().enumerate() {
        assert_eq!(messages[index]["message"], format!("private {mode}"));
        assert_eq!(messages[index]["agent"]["session_id"], *mode);
    }
    assert_eq!(read(&host), json!([]));
    assert!(run(crate::mailbox::notice(&host, "recipient")).is_none());
    host.running_sessions.lock().unwrap().clear();
    finish_turn(&host);
    assert!(host.run_turns.lock().unwrap().is_empty());
}

#[test]
fn completion_wakes_once_for_mail_that_arrived_during_the_final_response() {
    let host = recipient();
    host.running_sessions.lock().unwrap().push("recipient".into());
    send(&host, "first", "private one", "auto");
    send(&host, "second", "private two", "queue");
    host.running_sessions.lock().unwrap().clear();
    finish_turn(&host);
    finish_turn(&host);
    let turns = host.run_turns.lock().unwrap();
    assert_eq!(turns.len(), 1);
    assert!(turns[0].prompt.contains("2 unread messages"));
    assert!(!turns[0].prompt.contains("private"));
    assert_eq!(read(&host).as_array().unwrap().len(), 2);
}

#[test]
fn approval_defers_the_wake_until_the_session_finishes() {
    let host = recipient();
    host.checkpoints.lock().unwrap().insert(
        "recipient".into(),
        json!({
            "session_id":"recipient", "turn_id":1, "step":1, "max_steps":8, "messages":[],
            "phase":{"phase":"pending_approval","call_id":"call","request_id":"approval"},
            "model_config":{"provider":"mock","model":"test"}
        }),
    );
    send(&host, "sender", "private", "auto");
    finish_turn(&host);
    assert!(host.run_turns.lock().unwrap().is_empty());
    assert!(host.spawn_calls.lock().unwrap().is_empty());
    host.checkpoints.lock().unwrap().clear();
    finish_turn(&host);
    assert_eq!(host.run_turns.lock().unwrap().len(), 1);
}

#[test]
fn completion_retries_if_the_turn_guard_has_not_been_released_yet() {
    let host = recipient();
    host.running_sessions.lock().unwrap().push("recipient".into());
    send(&host, "sender", "private", "auto");
    finish_turn(&host);
    assert!(host.run_turns.lock().unwrap().is_empty());
    host.running_sessions.lock().unwrap().clear();
    flush(&host);
    assert_eq!(host.run_turns.lock().unwrap().len(), 1);
    assert!(host.spawn_calls.lock().unwrap().is_empty());
}

#[test]
fn idle_wake_mentions_the_whole_unread_count_and_never_injects_the_body() {
    let host = recipient();
    send(&host, "sender", "private one", "auto");
    assert!(host.run_turns.lock().unwrap().is_empty());
    flush(&host);
    send(&host, "sender", "private two", "restart");
    flush(&host);
    assert!(host.cancelled.lock().unwrap().is_empty());
    let turns = host.run_turns.lock().unwrap();
    assert_eq!(turns.len(), 2);
    assert!(turns[0].prompt.contains("1 unread message in your mailbox"));
    assert!(turns[1].prompt.contains("2 unread messages in your mailbox"));
    assert!(
        turns
            .iter()
            .all(|t| t.prompt.contains("read_mailbox") && !t.prompt.contains("private"))
    );
    assert_eq!(read(&host).as_array().unwrap().len(), 2);
}

#[test]
fn queued_wakes_coalesce_and_recheck_the_mailbox_and_turn_at_execution() {
    let host = recipient();
    let post = || {
        invoke(
            &host,
            "sender",
            "send_to_thread",
            json!({
                "thread_id":"recipient", "message":"private"
            }),
        )
    };
    post();
    post();
    flush(&host);
    assert_eq!(host.run_turns.lock().unwrap().len(), 1);
    assert!(
        host.run_turns.lock().unwrap()[0]
            .prompt
            .contains("2 unread messages")
    );
    post();
    assert_eq!(read(&host).as_array().unwrap().len(), 3);
    flush(&host);
    post();
    host.running_sessions.lock().unwrap().push("recipient".into());
    flush(&host);
    assert_eq!(host.run_turns.lock().unwrap().len(), 1);
    host.running_sessions.lock().unwrap().clear();
    finish_turn(&host);
    assert_eq!(host.run_turns.lock().unwrap().len(), 2);
    assert_eq!(read(&host).as_array().unwrap().len(), 1);
}

#[test]
fn racing_turn_admission_does_not_fail_or_duplicate_delivery() {
    let host = recipient();
    host.fail_sessions.lock().unwrap().insert("recipient".into());
    send(&host, "sender", "private", "restart");
    flush(&host);
    assert_eq!(host.run_turns.lock().unwrap().len(), 1);
    host.fail_sessions.lock().unwrap().clear();
    finish_turn(&host);
    finish_turn(&host);
    assert_eq!(host.run_turns.lock().unwrap().len(), 2);
    let mail = read(&host);
    assert_eq!(mail.as_array().unwrap().len(), 1);
    assert_eq!(mail[0]["message"], "private");
}

#[test]
fn busy_child_keeps_its_execution_guard_and_task_state() {
    let host = FakeHost::with_executor();
    let task = invoke(
        &host,
        "parent",
        "delegate_task",
        json!({"task":"Work", "provider_id":"mock"}),
    );
    let child = task["task"]["child_session_id"].as_str().unwrap();
    let id = task["task"]["task_id"].as_str().unwrap();
    run(crate::store::set_task_executing(&host, id, true)).unwrap();
    let result = invoke(
        &host,
        "parent",
        "send_to_thread",
        json!({
            "thread_id":child, "message":"Update", "mode":"restart", "wait":true
        }),
    );
    assert_eq!(result["dispatched"], true);
    assert!(run(crate::store::is_task_executing(&host, id)).unwrap());
    assert_eq!(
        json!(run(crate::store::load_task(&host, id)).unwrap()),
        task["task"]
    );
    assert!(host.cancelled.lock().unwrap().is_empty());
    assert!(host.run_turns.lock().unwrap().is_empty());
    assert_eq!(
        invoke(&host, child, "read_mailbox", json!({}))["messages"][0]["message"],
        "Update"
    );
}

#[test]
fn peer_delivery_stores_mail_at_destination_before_returning_a_wake_prompt() {
    let host = recipient();
    let prompt: String = call_orch(
        &host,
        "_post_mail",
        json!({
            "thread_id":"recipient", "agent":{"session_id":"remote"}, "message":"private"
        }),
    );
    assert!(prompt.contains("read_mailbox") && !prompt.contains("private"));
    let wake: String = call_orch(&host, "_claim_mailbox_wake", json!("recipient"));
    assert_eq!(wake, prompt);
    finish_turn(&host);
    assert!(host.run_turns.lock().unwrap().is_empty());
    assert_eq!(read(&host)[0]["agent"]["session_id"], "remote");
}

#[test]
fn busy_peer_rearms_only_if_mail_has_not_been_read_in_the_meantime() {
    for drained in [false, true] {
        let host = recipient();
        let _: String = call_orch(
            &host,
            "_post_mail",
            json!({"thread_id":"recipient", "message":"private"}),
        );
        let _: String = call_orch(&host, "_claim_mailbox_wake", json!("recipient"));
        if drained {
            assert_eq!(read(&host)[0]["message"], "private");
        }
        let _: () = call_orch(&host, "_rearm_mailbox_wake", json!("recipient"));
        finish_turn(&host);
        finish_turn(&host);
        assert_eq!(host.run_turns.lock().unwrap().len(), usize::from(!drained));
    }
}

#[test]
fn previews_and_budget_omissions_remain_unread_in_order() {
    let host = recipient();
    host.running_sessions
        .lock()
        .unwrap()
        .push("recipient".into());
    let long = "大".repeat(3000);
    for body in ["first", "second", &long, "last"] {
        send(&host, "sender", body, "auto");
    }
    let mail = |args| invoke(&host, "recipient", "read_mailbox", args);
    let peek = mail(json!({"peek":true,"full":true}));
    assert_eq!(peek["remaining"], 4);
    assert_eq!(peek["messages"][2]["message"], long);
    assert_eq!(mail(json!({"max_bytes":1}))["remaining"], 4);
    assert_eq!(mail(json!({"limit":1}))["remaining"], 3);
    let preview = mail(json!({}));
    assert_eq!(preview["messages"][0]["message"], "second");
    assert_eq!(preview["page"]["omitted_chars"], 1000);
    assert_eq!(preview["remaining"], 2);
    assert!(run(crate::mailbox::wake_pending(&host, "recipient")).unwrap());
    let recovered = mail(json!({"limit":1,"full":true}));
    assert_eq!(recovered["messages"][0]["message"], long);
    assert_eq!(recovered["remaining"], 1);
    assert_eq!(mail(json!({"full":true}))["remaining"], 0);
    assert!(!run(crate::mailbox::wake_pending(&host, "recipient")).unwrap());
}

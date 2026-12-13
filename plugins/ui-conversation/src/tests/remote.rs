#![allow(clippy::unwrap_used)]

use serde_json::json;

use super::{FakeHost, action, block_on};

#[test]
fn turn_running_follows_the_thread_runtime() {
    let host = FakeHost::default();
    *host.remote_running.lock().unwrap() = vec!["remote-1".to_owned()];
    assert!(block_on(crate::chat::turn_running(&host, Some("remote-1"))));
    assert!(!block_on(crate::chat::turn_running(&host, Some("idle-1"))));
    assert!(!block_on(crate::chat::turn_running(&host, None)));
}

#[test]
fn stop_turn_goes_through_runtimes() {
    let host = FakeHost::default();
    host.seed_studio(json!({ "selected_session_id": "remote-1" }));
    assert!(action(&host, "stop_turn", json!({})).ok);
    let calls = host.calls.lock().unwrap().clone();
    assert!(calls.contains(&"service.runtimes.cancel_turn".to_owned()));
    assert!(!calls.contains(&"service.loop.cancel_turn".to_owned()));
}

#[test]
fn repeated_prompt_is_pending_only_until_the_new_event_is_visible() {
    let host = FakeHost::default();
    host.seed_studio(json!({"selected_session_id":"sess-tools"}));
    let append = |seq| {
        let event = super::tool_event(seq, "user_message", json!({"content":"repeat"}));
        host.events
            .lock()
            .unwrap()
            .entry("sess-tools".into())
            .or_default()
            .push(event);
    };
    append(1);
    block_on(crate::pending::save(
        &host,
        "sess-tools",
        "repeat",
        &[],
        &[],
    ))
    .unwrap();
    let pending = super::render(&host);
    assert!(pending.contains("user-pending") && pending.contains("Starting..."));
    assert!(pending.contains("\"id\":\"user-1\""));
    append(2);
    for _ in 0..2 {
        let recorded = super::render(&host);
        assert!(!recorded.contains("user-pending"));
        assert!(recorded.contains("\"id\":\"user-2\""));
    }
}

#[test]
fn validation_failure_clears_unbound_draft_without_creating_session_or_status() {
    let host = FakeHost::default();
    assert!(!action(&host, "send_prompt", json!({"text":"oops"})).ok);
    assert!(host.sessions().is_empty());
    let store = host.store.lock().unwrap();
    assert!(
        store
            .keys()
            .all(|(ns, _)| ns != "loop_pending_user" && ns != "loop_status")
    );
}

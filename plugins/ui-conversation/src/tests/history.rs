#![allow(clippy::unwrap_used)]

use serde_json::json;

use super::{FakeHost, SessionEvent, action, render, tool_event};

fn append(host: &FakeHost, id: &str, seq: u64) {
    let payload = json!({"content":format!("history-{id}-{seq}-end")});
    host.events
        .lock()
        .unwrap()
        .entry(id.into())
        .or_default()
        .push(SessionEvent {
            session_id: id.into(),
            ..tool_event(seq, "user_message", payload)
        });
}

#[test]
fn oversized_pages_shrink_without_skipping_or_duplicating_events() {
    let _guard = super::RENDER_LOCK.lock().unwrap();
    let host = FakeHost::default();
    host.seed_studio(json!({"selected_session_id":"large"}));
    for i in 1..=1005 {
        append(&host, "large", i);
    }
    *host.history_fault.lock().unwrap() = Some(4);
    let tree = render(&host);
    for i in [1, 4, 5, 1000, 1005] {
        assert!(tree.contains(&format!("history-large-{i}-end")));
    }
    let requests = host.page_requests.lock().unwrap();
    assert!(requests.iter().all(|(_, limit)| limit.is_some()));
    assert_eq!(requests.last(), Some(&(1004, Some(4))));
    assert!(!tree.contains("retry_history"));
}

#[test]
fn bad_refresh_keeps_last_good_history_and_can_retry_without_sending_a_turn() {
    let _guard = super::RENDER_LOCK.lock().unwrap();
    let host = FakeHost::default();
    host.seed_studio(json!({"selected_session_id":"stale"}));
    append(&host, "stale", 1);
    assert!(render(&host).contains("history-stale-1-end"));
    append(&host, "stale", 2);
    *host.history_fault.lock().unwrap() = Some(0);
    let failed = render(&host);
    assert!(failed.contains("history-stale-1-end"));
    assert!(failed.contains("retry_history"));
    assert!(!failed.contains("history-stale-2-end"));
    host.seed_studio(json!({"selected_session_id":"other"}));
    append(&host, "other", 1);
    let other = render(&host);
    assert!(other.contains("retry_history"));
    assert!(!other.contains("history-stale"));
    host.seed_studio(json!({"selected_session_id":"stale"}));
    *host.history_fault.lock().unwrap() = None;
    assert!(action(&host, "retry_history", json!({})).ok);
    assert!(host.runtime_turns.lock().unwrap().is_empty());
    let recovered = render(&host);
    assert!(!recovered.contains("retry_history"));
    assert!(recovered.contains("history-stale-2-end"));
}

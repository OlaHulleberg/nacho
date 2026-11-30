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

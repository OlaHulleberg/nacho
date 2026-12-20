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

#[test]
fn identical_prompts_and_forks_get_random_128_bit_ids() {
    let host = FakeHost::default();
    *host.providers.lock().unwrap() = super::provider_state(true);
    *host.runtimes.lock().unwrap() = super::runtimes(true);
    let create = || {
        host.seed_studio(json!({}));
        assert!(action(&host, "send_prompt", json!({"text":"repeat"})).ok);
        let thread = host.sessions().last().unwrap().id.clone();
        let fork = action(&host, "fork_session", json!({}));
        assert!(fork.ok);
        let fork = fork.data["session_id"].as_str().unwrap().to_owned();
        for (id, prefix) in [(&thread, "thread-"), (&fork, "fork-")] {
            let suffix = id.strip_prefix(prefix).unwrap();
            assert_eq!(suffix.len(), 32);
            assert!(
                suffix
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            );
        }
        (thread, fork)
    };
    let first = create();
    let second = create();
    assert_ne!(first.0, second.0);
    assert_ne!(first.1, second.1);
}

#[test]
fn missing_registry_never_falls_back_or_appends_local_history_for_remote_thread() {
    let host = FakeHost {
        registry_missing: true,
        ..FakeHost::default()
    };
    *host.providers.lock().unwrap() = super::provider_state(true);
    host.seed_studio(json!({"selected_session_id":"s"}));
    host.store
        .lock()
        .unwrap()
        .insert(("runtime_threads".into(), "s".into()), json!("remote"));
    for method in ["send_prompt", "stop_turn"] {
        let result = action(&host, method, json!({"text":"continue"}));
        assert!(!result.ok);
        assert!(result.message.unwrap().contains("remote"));
    }
    let calls = host.calls.lock().unwrap();
    for method in ["run_turn", "resume", "cancel_turn", "turn_status"] {
        assert!(!calls.contains(&format!("service.loop.{method}")));
    }
    assert!(!calls.contains(&"service.session.append_event".to_owned()));
}

#[test]
fn missing_registry_still_allows_local_and_unassigned_threads() {
    let host = FakeHost {
        registry_missing: true,
        ..FakeHost::default()
    };
    *host.running.lock().unwrap() = true;
    host.store
        .lock()
        .unwrap()
        .insert(("runtime_threads".into(), "s".into()), json!("local"));
    for id in ["s", "unassigned"] {
        assert!(block_on(crate::chat::turn_running(&host, Some(id))));
        let result = block_on(crate::runtime::turn_call::<serde_json::Value>(
            &host,
            id,
            "steer",
            &json!({"session_id":id, "content":"hello"}),
        ));
        assert!(result.is_ok());
    }
}

#[test]
fn busy_remote_turn_returns_the_draft_failure_without_writing_history() {
    let busy = nacho_kernel::KernelError::plugin("turn_busy", "Already running.");
    for (error, message) in [
        (
            super::HostError::new("turn_busy", "Already running."),
            "turn_busy: Already running.",
        ),
        (
            super::HostError::new("kernel", busy.to_string()),
            "Already running.",
        ),
    ] {
        assert_busy_failure(error, message);
    }
}

#[test]
fn remote_workspace_conflict_is_not_reported_as_runtime_unavailable() {
    let host = FakeHost {
        turn_error: Some(super::HostError::new(
            "workspace_conflict",
            "Concurrent workspace edit: src/lib.rs",
        )),
        ..FakeHost::default()
    };
    *host.providers.lock().unwrap() = super::provider_state(true);
    host.seed_studio(json!({"selected_session_id":"s"}));
    host.store
        .lock()
        .unwrap()
        .insert(("runtime_threads".into(), "s".into()), json!("remote"));
    let result = action(&host, "send_prompt", json!({"text": "continue"}));
    assert!(!result.ok);
    let message = result.message.unwrap_or_default();
    assert!(message.contains("workspace_conflict"), "{message}");
    assert!(message.contains("Concurrent workspace edit: src/lib.rs"), "{message}");
    assert!(!message.contains("runtime_unavailable"), "{message}");
}

fn assert_busy_failure(error: super::HostError, message: &str) {
    let host = FakeHost {
        turn_error: Some(error),
        ..FakeHost::default()
    };
    *host.providers.lock().unwrap() = super::provider_state(true);
    host.seed_studio(json!({"selected_session_id":"s"}));
    host.store
        .lock()
        .unwrap()
        .insert(("runtime_threads".into(), "s".into()), json!("remote"));
    let result = action(&host, "send_prompt", json!({"text":"continue"}));
    assert!(!result.ok);
    assert_eq!(result.message.as_deref(), Some(message));
    let calls = host.calls.lock().unwrap();
    assert!(!calls.contains(&"service.session.append_event".to_owned()));
}

#![allow(clippy::unwrap_used)]

use serde_json::json;

use super::{FakeHost, action};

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
fn remote_prompt_uses_busy_fallback_without_status_probe() {
    let host = FakeHost::default();
    *host.providers.lock().unwrap() = super::provider_state(true);
    host.seed_studio(json!({"selected_session_id":"s"}));
    host.store
        .lock()
        .unwrap()
        .insert(("runtime_threads".into(), "s".into()), json!("remote"));
    let result = action(&host, "send_prompt", json!({"text":"continue"}));
    assert!(result.ok);
    assert!(host.runtime_turns.lock().unwrap()[0].queue_if_busy);
    assert!(
        !host
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|s| s.ends_with(".turn_status"))
    );
}

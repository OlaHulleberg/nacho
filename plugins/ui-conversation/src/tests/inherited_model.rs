#![allow(clippy::unwrap_used)]

use std::sync::Mutex;

use serde_json::{Value, json};

use super::{FakeHost, block_on};
use crate::providers::{get_state, resolve_for_session, thread_state};

fn preset(id: &str, ready: bool) -> Value {
    json!({
        "id": id, "label": id, "protocol": "shared", "default_base_url": "",
        "models": ["model"], "key_source": if ready { "stored" } else { "missing" },
    })
}

fn host(presets: Vec<Value>, ready: bool) -> FakeHost {
    FakeHost {
        providers: Mutex::new(json!({
            "providers": presets,
            "active_provider_id": "chosen", "active_account_id": "account",
            "active_model": "model", "ready": ready, "active_supports_vision": ready,
            "active_reasoning_effort": "high"
        })),
        checkpoint: Some(json!({
            "model_config": {
                "provider": "shared", "model": "model", "account_id": "old-account",
            }
        })),
        ..FakeHost::default()
    }
}

fn assert_inherited(host: &FakeHost) {
    let shown = block_on(thread_state(host, Some("thread"))).unwrap();
    assert_eq!(shown, block_on(get_state(host)));
    let resolved = block_on(resolve_for_session(host, Some("thread")));
    assert_eq!(shown.active_provider_id, resolved.config.provider);
    assert_eq!(shown.active_model, resolved.config.model);
    assert_eq!(shown.ready, resolved.ready);
    assert_eq!(shown.active_supports_vision, resolved.supports_vision);
    assert!(host.store.lock().unwrap().is_empty());
}

#[test]
fn protocol_checkpoint_never_selects_a_preset_by_order() {
    for other_ready in [false, true] {
        let mut presets = vec![preset("other", other_ready), preset("chosen", true)];
        assert_inherited(&host(presets.clone(), true));
        presets.reverse();
        assert_inherited(&host(presets, true));
    }
}

#[test]
fn ambiguous_missing_or_stale_checkpoint_does_not_replace_active_state() {
    for other_ready in [false, true] {
        let presets = vec![preset("other", other_ready), preset("chosen", false)];
        assert_inherited(&host(presets, false));
    }
    let mut app = host(vec![preset("chosen", true)], true);
    app.checkpoint = Some(json!({"model_config": {"provider": "removed", "model": "old"}}));
    assert_inherited(&app);
}

#[test]
fn pinned_id_is_not_a_protocol_even_when_missing_or_disabled() {
    for (id, ready) in [("shared", false), ("disabled", false), ("chosen", true)] {
        let app = host(
            vec![preset("chosen", true), preset("disabled", false)],
            true,
        );
        app.store.lock().unwrap().insert(
            ("thread_model".into(), "thread".into()),
            json!({"provider_id": id, "model": "model"}),
        );
        let shown = block_on(thread_state(&app, Some("thread"))).unwrap();
        assert_eq!(shown.active_provider_id, id);
        assert_eq!(
            shown.active_account_id.as_deref(),
            ready.then_some("account")
        );
        assert_eq!(shown.ready, ready);
    }
}

use nacho_contracts::session::{SetTitleRes, TitleSource};
use nacho_contracts::topics;

use super::*;

fn auto_title() -> Value {
    json!({
        "id": "s", "title": "  Automatic  ", "source": "auto",
        "only_if_not_manual": true, "expected_title": "Original"
    })
}

fn current(store: &FakeStore) -> Value {
    call(store, "get_session", &json!({"id": "s"}))["session"].clone()
}

#[test]
fn title_change_preserves_order_and_emits_only_a_ui_update() {
    let store = FakeStore::default();
    let before = call(&store, "create_session", &session("s", "Original"));
    assert_eq!(before["title_source"], "seed");
    call(&store, "create_session", &session("new", "Newer"));
    let response: SetTitleRes =
        serde_json::from_value(call(&store, "set_title", &auto_title())).expect("set title result");
    assert!(response.updated);
    let meta = response.session.expect("updated session");
    assert_eq!(meta.title_source, TitleSource::Auto);
    assert_eq!(meta.title, "Automatic");
    assert_eq!(meta.updated_at_ms, before["updated_at_ms"]);
    assert_eq!(current(&store), json!(meta));
    let manual = json!({"id":"s", "title":"Manual", "source":"manual"});
    assert_eq!(call(&store, "set_title", &manual)["updated"], true);
    assert_eq!(current(&store)["updated_at_ms"], before["updated_at_ms"]);
    let listed = call(&store, "list_sessions", &Value::Null);
    assert_eq!(listed["sessions"][0]["id"], "new");
    store.with(|state| {
        assert!(state.logs.is_empty());
        assert_eq!(state.emitted.len(), 2);
        for (topic, event) in &state.emitted {
            assert_eq!(topic, topics::UI_UPDATED);
            assert_eq!(event["session_id"], "s");
        }
    });
}

#[test]
fn stale_expected_title_and_blank_title_do_not_write_or_emit() {
    let store = FakeStore::default();
    let before = call(&store, "create_session", &session("s", "Changed"));
    let response = call(&store, "set_title", &auto_title());
    assert_eq!(response, json!({"updated":false, "session":before}));
    let body = serde_json::to_vec(&session("s", " \t\n")).expect("request");
    let error = block_on(api::handle(&store, "set_title", &body)).expect_err("blank");
    assert_eq!(error.code, "invalid_title");
    assert_eq!(current(&store), before);
    assert!(store.with(|state| state.emitted.is_empty()));
}

#[test]
fn competing_manual_write_with_the_same_text_blocks_late_auto_title() {
    let store = FakeStore::default();
    call(&store, "create_session", &session("s", "Original"));
    let manual = json!({"id":"s", "title":"Original", "source":"manual"});
    store.with(|state| state.before_compare = Some(("set_title", manual)));
    let response = call(&store, "set_title", &auto_title());
    assert_eq!(response["updated"], false);
    assert_eq!(response["session"]["title_source"], "manual");
    assert_eq!(current(&store)["title"], "Original");
    assert_eq!(call(&store, "set_title", &auto_title())["updated"], false);
    assert_eq!(store.with(|state| state.emitted.len()), 1);
}

#[test]
fn retry_rechecks_title_and_does_not_resurrect_deleted_sessions() {
    let store = FakeStore::default();
    call(&store, "create_session", &session("s", "Original"));
    let other = json!({"id":"s", "title":"First", "source":"auto"});
    store.with(|state| state.before_compare = Some(("set_title", other)));
    let response = call(&store, "set_title", &auto_title());
    assert_eq!(response["updated"], false);
    assert_eq!(current(&store)["title"], "First");
    store.with(|state| state.before_compare = Some(("delete_session", json!({"id":"s"}))));
    let result = call(&store, "set_title", &session("s", "Late"));
    assert_eq!(result, json!({"updated":false, "session":null}));
    assert!(current(&store).is_null());
    let topics = store.with(|state| {
        state
            .emitted
            .iter()
            .map(|(topic, _)| topic.clone())
            .collect::<Vec<_>>()
    });
    assert_eq!(
        topics,
        [
            topics::UI_UPDATED,
            nacho_contracts::file_store::OUTPUT_CHANGES
        ]
    );
}

#[test]
fn archive_and_activity_retry_without_clobbering_competing_renames() {
    let store = FakeStore::default();
    let legacy = session("s", "Original");
    block_on(store.kv_put("sessions", "s", legacy)).expect("legacy");
    let manual = json!({"id":"s", "title":"Edited", "source":"manual"});
    store.with(|state| state.before_compare = Some(("set_title", manual)));
    call(&store, "set_archived", &json!({"id":"s", "archived":true}));
    assert_eq!(current(&store)["title"], "Edited");
    let second = json!({"id":"s", "title":"Final", "source":"manual"});
    store.with(|state| state.before_compare = Some(("set_title", second)));
    call(
        &store,
        "append_event",
        &json!({"session_id":"s","kind":"user","payload":{}}),
    );
    let result = current(&store);
    assert_eq!(result["title"], "Final");
    assert_eq!(result["title_source"], "manual");
    assert_eq!(result["archived"], true);
    assert!(result["updated_at_ms"].as_u64().expect("timestamp") > 0);
}

#[test]
fn manual_rename_retries_after_concurrent_auto_title() {
    let store = FakeStore::default();
    call(&store, "create_session", &session("s", "Original"));
    store.with(|state| state.before_compare = Some(("set_title", auto_title())));
    let manual = json!({"id":"s", "title":"Final", "source":"manual"});
    let result = call(&store, "set_title", &manual);
    assert_eq!(result["updated"], true);
    assert_eq!(current(&store)["title"], "Final");
    assert_eq!(current(&store)["title_source"], "manual");
    assert_eq!(store.with(|state| state.emitted.len()), 2);
}

#[test]
fn concurrent_conditional_writers_have_only_one_winner() {
    let store = FakeStore::default();
    call(&store, "create_session", &session("s", "Original"));
    let ready = std::sync::Barrier::new(2);
    let compete = |title: &str| {
        let mut request = auto_title();
        request["title"] = json!(title);
        ready.wait();
        call(&store, "set_title", &request)
    };
    let (left, right) = std::thread::scope(|scope| {
        let left = scope.spawn(|| compete("Left"));
        let right = compete("Right");
        (left.join().expect("writer"), right)
    });
    assert_ne!(left["updated"], right["updated"]);
    assert_eq!(left["session"], right["session"]);
    assert_eq!(current(&store), left["session"]);
    assert_eq!(store.with(|state| state.emitted.len()), 1);
}

#[test]
fn activity_touch_survives_exhausted_compare_contention() {
    let store = FakeStore::default();
    call(&store, "create_session", &session("s", "Original"));
    store.with(|state| state.reject_compares = usize::MAX);
    let event = call(
        &store,
        "append_event",
        &json!({"session_id":"s","kind":"user","payload":{"text":"hi"}}),
    );
    assert_eq!(event["seq"], 1);
    let events = call(&store, "get_events", &json!({"session_id":"s"}));
    assert_eq!(events["events"].as_array().expect("events").len(), 1);
    assert_eq!(store.with(|state| state.emitted.len()), 1);
}

#[test]
fn exhausted_title_update_reports_unchanged_without_error() {
    let store = FakeStore::default();
    call(&store, "create_session", &session("s", "Original"));
    store.with(|state| state.reject_compares = usize::MAX);
    let response = call(
        &store,
        "set_title",
        &json!({"id":"s","title":"Renamed","source":"manual"}),
    );
    assert_eq!(response["updated"], false);
    assert_eq!(response["session"]["title"], "Original");
    assert!(store.with(|state| state.emitted.is_empty()));
}

#[test]
fn explicit_regeneration_can_replace_only_the_expected_manual_title() {
    let store = FakeStore::default();
    call(&store, "create_session", &session("s", "Seed"));
    let manual = json!({"id":"s","source":"manual","title":"Original"});
    let mut request = auto_title();
    request["only_if_not_manual"] = json!(false);
    call(&store, "set_title", &manual);
    assert_eq!(call(&store, "set_title", &request)["updated"], true);
    call(&store, "set_title", &manual);
    let edit = json!({"id":"s","source":"manual","title":"Edited"});
    store.with(|state| state.before_compare = Some(("set_title", edit)));
    assert_eq!(call(&store, "set_title", &request)["updated"], false);
    assert_eq!(current(&store)["title"], "Edited");
}

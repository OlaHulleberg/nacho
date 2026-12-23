use super::*;

fn current(store: &FakeStore) -> Value {
    call(store, "get_session", &json!({"id": "s"}))["session"].clone()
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

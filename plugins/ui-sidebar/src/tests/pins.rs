use super::*;

fn pin(host: &FakeHost, id: &str) {
    assert!(action(host, "pin_thread", json!({"session_id": id})).ok);
}

fn pins(host: &FakeHost) -> Vec<String> {
    block_on(crate::state::load_sidebar_ui(host)).pinned_threads
}

#[test]
fn archive_undo_restores_the_original_pin_slot_and_delete_clears_it() {
    let host = FakeHost::default();
    for id in ["a", "b", "c"] {
        host.seed_session(id, id, None);
        pin(&host, id);
    }
    let b = json!({"session_id":"b"});
    action(&host, "archive_session", b.clone());
    action(&host, "toggle_archived", Value::Null);
    assert_eq!(pins(&host), ["a", "c"]);
    let root = tree(&host);
    let archived = find(&root, "thread-b").expect("archived");
    assert!(find(archived, "thread-pin-b").is_none());
    assert!(archived["style"]["drop"].is_null());
    let undo = find(&root, "undo-archive").expect("undo")["payload"].clone();
    action(&host, "undo_archive", undo);
    assert_eq!(pins(&host), ["a", "b", "c"]);
    action(&host, "delete_session", b);
    assert_eq!(pins(&host), ["a", "c"]);
}

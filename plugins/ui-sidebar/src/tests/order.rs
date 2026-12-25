use super::*;

#[allow(clippy::expect_used)]
fn order(host: &FakeHost) -> Vec<String> {
    let root = tree(host);
    find(&root, "sidebar-threads").expect("thread list")["children"]
        .as_array()
        .expect("rows")
        .iter()
        .filter_map(|row| row["children"][0]["payload"]["session_id"].as_str())
        .map(str::to_owned)
        .collect()
}

#[allow(clippy::expect_used)]
fn drag(host: &FakeHost, from: &str, to: &str) {
    let root = tree(host);
    let source = find(&root, &format!("thread-{from}")).expect("source");
    let target = find(&root, &format!("thread-{to}")).expect("target");
    let drag = &source["style"]["drag"];
    let drop = &target["style"]["drop"];
    assert_eq!(drag["channel"], drop["channel"]);
    let payload = json!({"dragged": drag["payload"], "target": drop["payload"]});
    let action_id = drop["action_id"].as_str().expect("drop action");
    assert!(action(host, action_id, payload).ok);
}

#[test]
fn new_threads_lead_without_activity_displacing_manual_order() {
    let host = FakeHost::default();
    for id in ["z", "middle", "a"] {
        host.create_session(json!({"id": id})).unwrap();
    }
    host.sessions.lock().unwrap()[0].updated_at_ms = 100;
    assert_eq!(order(&host), ["a", "middle", "z"]);
    drag(&host, "z", "a");
    assert_eq!(order(&host), ["z", "a", "middle"]);
    for id in ["new", "newer"] {
        host.create_session(json!({"id": id})).unwrap();
    }
    host.sessions.lock().unwrap()[1].updated_at_ms = 500;
    assert_eq!(order(&host), ["newer", "new", "z", "a", "middle"]);
    drag(&host, "newer", "middle");
    assert_eq!(order(&host), ["new", "z", "a", "middle", "newer"]);
}

#[test]
fn pins_and_threads_reorder_independently_and_reject_invalid_drops() {
    let host = FakeHost::default();
    for id in ["a", "b", "c", "d", "hidden", "child"] {
        host.seed_session(id, id, None);
    }
    host.sessions.lock().unwrap()[5].kind = SessionKind::Subagent;
    action(&host, "archive_session", json!({"session_id":"hidden"}));
    for id in ["a", "b"] {
        action(&host, "pin_thread", json!({"session_id":id}));
    }
    let root = tree(&host);
    let pinned = find(&root, "thread-a").unwrap();
    let regular = find(&root, "thread-c").unwrap();
    assert_ne!(
        pinned["style"]["drag"]["channel"],
        regular["style"]["drop"]["channel"]
    );
    drag(&host, "b", "a");
    drag(&host, "c", "d");
    host.create_session(json!({"id":"new"})).unwrap();
    assert_eq!(order(&host), ["b", "a", "new", "c", "d"]);
    for id in ["a", "hidden", "child", "missing"] {
        let payload = json!({"dragged":{"session_id":id},"target":{"session_id":"c"}});
        assert!(!action(&host, "reorder_thread", payload).ok);
    }
    assert_eq!(order(&host), ["b", "a", "new", "c", "d"]);
}

#[test]
fn filtered_drag_preserves_other_threads_and_inline_submit_follows_visible_order() {
    let host = FakeHost::default();
    host.seed_session("a", "match", None);
    host.seed_session("b", "other", None);
    host.seed_session("c", "match", Some("b"));
    action(&host, "set_search", json!({"text":"match"}));
    assert_eq!(order(&host), ["c", "a"]);
    drag(&host, "a", "c");
    assert_eq!(order(&host), ["a", "c"]);
    action(&host, "search_submit", Value::Null);
    let studio = block_on(crate::state::load(&host)).unwrap();
    assert_eq!(studio.selected_session_id.as_deref(), Some("a"));
    assert_eq!(order(&host), ["a", "c", "b"]);
}

#[test]
fn pin_and_archive_preserve_custom_position_until_deletion() {
    let host = FakeHost::default();
    for id in ["a", "b", "c"] {
        host.seed_session(id, id, None);
    }
    drag(&host, "a", "b");
    let a = json!({"session_id":"a"});
    action(&host, "pin_thread", a.clone());
    action(&host, "unpin_thread", a.clone());
    assert_eq!(order(&host), ["c", "a", "b"]);
    action(&host, "archive_session", a.clone());
    assert_eq!(order(&host), ["c", "b"]);
    action(&host, "unarchive_session", a.clone());
    assert_eq!(order(&host), ["c", "a", "b"]);
    action(&host, "delete_session", a);
    assert_eq!(
        block_on(crate::state::load_sidebar_ui(&host)).thread_order,
        ["c", "b"]
    );
}

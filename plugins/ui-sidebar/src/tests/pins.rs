use super::*;

fn pin(host: &FakeHost, id: &str) {
    assert!(action(host, "pin_thread", json!({"session_id": id})).ok);
}

fn order(host: &FakeHost) -> Vec<String> {
    block_on(crate::render::surface(host))
        .map(|surface| scroll_child_ids(&surface, "sidebar-threads"))
        .unwrap_or_default()
}

fn pins(host: &FakeHost) -> Vec<String> {
    block_on(crate::state::load_sidebar_ui(host)).pinned_threads
}

#[test]
fn pin_and_unpin_controls_move_threads_without_changing_selection() {
    let host = FakeHost::default();
    host.seed_session_at("a", "Alpha", 1, 1);
    host.seed_session_at("b", "Beta", 2, 2);
    host.seed_session_at("c", "Gamma", 3, 3);
    host.select("b");
    let root = tree(&host);
    let recent = find(&root, "thread-a").expect("recent");
    assert!(recent["style"]["drag"].is_null() && recent["style"]["drop"].is_null());
    let button = find(recent, "thread-pin-a").expect("pin button");
    assert_eq!(button["action_id"], "pin_thread");
    assert_eq!(button["tooltip"], "Pin thread");
    assert_eq!(button["service"], SERVICE);
    assert!(action(&host, "pin_thread", button["payload"].clone()).ok);
    assert_eq!(order(&host), ["thread-a", "thread-c", "thread-b"]);

    let root = tree(&host);
    let list = find(&root, "sidebar-threads").expect("threads");
    let pinned = find(list, "thread-a").expect("pinned");
    assert_eq!(pinned["action_id"], "select_session");
    assert_eq!(
        find(pinned, "thread-pin-a").expect("button")["action_id"],
        "unpin_thread"
    );
    let menu = pinned["context_menu"]
        .as_array()
        .expect("menu")
        .iter()
        .find(|item| item["action_id"] == "unpin_thread")
        .expect("unpin item");
    assert_eq!(menu["label"], "Unpin thread");
    assert!(action(&host, "unpin_thread", menu["payload"].clone()).ok);
    assert_eq!(order(&host), ["thread-c", "thread-b", "thread-a"]);
    assert!(!render(&host).contains("sidebar-section-"));
    assert_eq!(host.studio()["selected_session_id"], "b");
}

#[test]
fn drop_moves_to_target_position_in_both_directions_and_survives_activity() {
    let host = FakeHost::default();
    for id in ["a", "b", "c"] {
        host.seed_session(id, id, None);
        pin(&host, id);
    }
    host.seed_session_at("d", "Recent", 10, 10);
    let root = tree(&host);
    let list = find(&root, "sidebar-threads").expect("threads");
    assert_eq!(list["children"][0]["children"][0]["value"], "Pinned");
    assert_eq!(list["children"][4]["children"][0]["value"], "Recent");
    let drag_onto = |from: &str, to: &str| {
        let root = tree(&host);
        let drag = &find(&root, from).expect("source")["style"]["drag"];
        let drop = &find(&root, to).expect("target")["style"]["drop"];
        assert_eq!(drag["channel"], drop["channel"]);
        assert_eq!(drop["service"], SERVICE);
        assert_eq!(drop["plugin_id"], crate::manifest::ID);
        let payload = json!({"dragged": drag["payload"], "target": drop["payload"]});
        assert!(
            action(
                &host,
                drop["action_id"].as_str().expect("drop action"),
                payload
            )
            .ok
        );
    };
    drag_onto("thread-a", "thread-c");
    assert_eq!(pins(&host), ["b", "c", "a"]);
    host.sessions.lock().expect("sessions")[0].updated_at_ms = 20;
    host.mark_running("a");
    block_on(api::mount(&host)).expect("remount");
    assert_eq!(
        order(&host),
        ["thread-b", "thread-c", "thread-a", "thread-d"]
    );
    drag_onto("thread-a", "thread-b");
    assert_eq!(pins(&host), ["a", "b", "c"]);
    drag_onto("thread-c", "thread-c");
    assert_eq!(
        order(&host),
        ["thread-a", "thread-b", "thread-c", "thread-d"]
    );
}

#[test]
fn invalid_pins_and_drops_leave_the_order_untouched() {
    let host = FakeHost::default();
    host.seed_session("a", "Alpha", None);
    host.seed_session("b", "Beta", None);
    host.seed_archived_session_at("old", "Archived", 1, 2);
    host.seed_subagent("child", "Agent", "a");
    pin(&host, "a");
    let emitted = host.emitted();
    pin(&host, "a");
    for id in ["old", "child", "missing", ""] {
        assert!(!action(&host, "pin_thread", json!({"session_id":id})).ok);
    }
    for (from, to) in [("a", "b"), ("b", "a"), ("a", "old"), ("missing", "a")] {
        let payload = json!({"dragged":{"session_id":from}, "target":{"session_id":to}});
        assert!(!action(&host, "reorder_pinned_thread", payload).ok);
    }
    assert!(!action(&host, "reorder_pinned_thread", Value::Null).ok);
    assert_eq!(host.emitted(), emitted);
    assert_eq!(pins(&host), ["a"]);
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

#[test]
fn inline_search_submits_first_visible_thread_in_pin_order() {
    let host = FakeHost::default();
    host.seed_session_at("a", "Alpha", 1, 1);
    host.seed_session_at("b", "Work one", 2, 2);
    host.seed_session_at("c", "Work two", 3, 3);
    pin(&host, "a");
    pin(&host, "b");
    action(&host, "set_search", json!({"text":"WORK"}));
    assert_eq!(order(&host), ["thread-b", "thread-c"]);
    action(&host, "search_submit", Value::Null);
    assert_eq!(host.studio()["selected_session_id"], "b");
    assert_eq!(order(&host), ["thread-a", "thread-b", "thread-c"]);
}

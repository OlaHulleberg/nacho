use super::*;

fn tree(host: &FakeHost) -> Value {
    serde_json::from_str::<Value>(&render(host)).unwrap_or_default()["root"].take()
}

fn find<'a>(root: &'a Value, id: &str) -> Option<&'a Value> {
    if root["id"] == id {
        return Some(root);
    }
    root["children"]
        .as_array()?
        .iter()
        .find_map(|child| find(child, id))
}

fn providers(active: &str) -> Value {
    let presets = ["a", "b"].map(|id| {
        json!({
            "id":id,"label":id,"protocol":"local","default_base_url":"","key_source":"missing",
            "models":[],"icon":format!("symbol-{id}")
        })
    });
    json!({"providers":presets,"active_provider_id":active,"active_model":"small","ready":true})
}

#[test]
fn provider_changes_only_affect_legacy_threads() {
    let host = FakeHost::default();
    for (id, record) in [
        ("one", json!({"provider_id":"a","model":"small"})),
        (
            "two",
            json!({"provider_id":"b","model":"large","reasoning_effort":null}),
        ),
        ("gone", json!({"provider_id":"missing"})),
        ("invalid", json!({})),
    ] {
        host.seed_session(id, id, None);
        host.store
            .lock()
            .expect("store")
            .insert(("thread_model".into(), id.into()), record);
    }
    host.seed_session("legacy", "legacy", None);
    action(&host, "archive_session", json!({"session_id":"two"}));
    action(&host, "toggle_archived", Value::Null);
    for active in ["a", "b"] {
        *host.provider_state.lock().expect("state") = Some(providers(active));
        host.calls.lock().expect("calls").clear();
        let root = tree(&host);
        for (id, expected) in [
            ("one", "a"),
            ("two", "b"),
            ("legacy", active),
            ("invalid", ""),
            ("gone", ""),
        ] {
            let row = find(&root, &format!("thread-{id}"))
                .expect("row")
                .to_string();
            for icon in ["a", "b"] {
                assert_eq!(row.contains(&format!("symbol-{icon}")), icon == expected);
            }
        }
        let calls = host.calls.lock().expect("calls");
        assert_eq!(calls.iter().filter(|s| s.ends_with(".kv_list")).count(), 2);
        assert_eq!(
            calls
                .iter()
                .filter(|s| s.as_str() == "service.providers.get_state")
                .count(),
            1
        );
    }
    *host.provider_state.lock().expect("state") = None;
    assert!(!render(&host).contains("symbol-"));
}

#[test]
fn archived_scroll_stays_bounded_and_neighbor_keys_survive_reversals() {
    let host = FakeHost::default();
    for i in 0..25 {
        host.seed_archived_session_at(&format!("old-{i}"), "Old", i, i);
    }
    for id in ["first", "middle", "last"] {
        host.seed_session(id, id, None);
    }
    action(&host, "toggle_archived", Value::Null);
    let root = tree(&host);
    let archived = find(&root, "sidebar-archived-list").expect("archive");
    assert_eq!(archived["style"]["height"], 172);
    assert_eq!(archived["children"].as_array().expect("rows").len(), 25);
    let before = find(&root, "sidebar-threads").expect("active");
    assert_eq!(before["style"]["flex_grow"], 1);
    let middle = json!({"session_id":"middle"});
    action(&host, "archive_session", middle.clone());
    let root = tree(&host);
    let after = find(&root, "sidebar-threads").expect("active");
    assert_eq!(
        before["children"][2]["style"]["key"],
        after["children"][1]["style"]["key"]
    );
    assert_eq!(
        after["children"][1]["style"]["layout_transition"]["duration_ms"],
        210
    );
    let stale = find(&root, "undo-archive").expect("undo")["payload"].clone();
    action(&host, "unarchive_session", middle.clone());
    action(&host, "archive_session", middle);
    action(&host, "undo_archive", stale);
    let root = tree(&host);
    assert!(find(&root, "thread-restore-middle").is_some());
    let undo = find(&root, "undo-archive").expect("undo")["payload"].clone();
    action(&host, "archive_session", json!({"session_id":"last"}));
    action(&host, "undo_archive", undo);
    let root = tree(&host);
    assert_eq!(
        root.to_string().matches(r#""id":"undo-archive""#).count(),
        1
    );
    let current = find(&root, "undo-archive").expect("undo")["payload"].clone();
    assert_eq!(current["session_id"], "last");
    action(&host, "undo_archive", current);
    let root = tree(&host);
    assert!(find(&root, "undo-archive").is_none());
    assert!(find(&root, "thread-restore-middle").is_some());
    assert!(find(&root, "thread-archive-last").is_some());
}

fn undo_timing(host: &FakeHost) -> (u64, u64) {
    let timers = host.timers.lock().unwrap_or_else(|e| e.into_inner());
    assert_eq!(timers.len(), 2);
    for timer in timers.values() {
        assert_eq!(timer.owner_plugin_id, crate::manifest::ID);
        assert_eq!(timer.topic, topics::UI_UPDATED);
        assert_eq!(timer.payload["slot"], "left_rail");
    }
    let slide = timers["nacho.ui.sidebar.undo.slide"].delay_ms;
    let end = timers["nacho.ui.sidebar.undo.remove"].delay_ms;
    assert_eq!(end, 5_000);
    assert_eq!(end - slide, u64::from(crate::state::UNDO_MOTION_MS));
    (slide, end)
}

#[test]
fn archive_undo_slides_in_then_expires_without_another_action() {
    let host = FakeHost::default();
    host.seed_session("one", "First", None);
    assert!(find(&tree(&host), "undo-archive").is_none());
    action(&host, "archive_session", json!({"session_id":"one"}));
    let root = tree(&host);
    let button = find(&root, "undo-archive").expect("undo");
    assert!(button["label"].is_null());
    assert_eq!(button["icon"], "undo-2");
    assert_eq!(button["variant"], "icon");
    assert_eq!(button["tooltip"], "Undo archive");
    let motion = |root: &Value| {
        let dock = root["children"]
            .as_array()
            .expect("rail")
            .iter()
            .find(|child| child["children"][0]["id"] == "sidebar-archived-toggle")
            .expect("dock");
        dock["children"][1]["style"].clone()
    };
    let enter = motion(&root);
    assert_eq!(enter["animation"]["kind"], "slide_right");
    assert_eq!(enter["exit"]["kind"], "slide_left");
    let (slide, end) = undo_timing(&host);

    *host.now_ms.lock().expect("clock") = slide;
    let exit = motion(&tree(&host));
    assert_ne!(enter["key"], exit["key"]);
    assert_eq!(exit["animation"]["kind"], "collapse_out");
    *host.now_ms.lock().expect("clock") = end;
    assert!(find(&tree(&host), "undo-archive").is_none());
    action(&host, "undo_archive", button["payload"].clone());
    action(&host, "toggle_archived", Value::Null);
    assert!(find(&tree(&host), "thread-restore-one").is_some());
}

#[test]
fn fresh_archive_restarts_undo_but_remount_does_not() {
    let host = FakeHost::default();
    for id in ["one", "two"] {
        host.seed_session(id, id, None);
        action(&host, "archive_session", json!({"session_id":id}));
        *host.now_ms.lock().expect("clock") += 3_000;
    }
    let root = tree(&host);
    let button = find(&root, "undo-archive").expect("new undo");
    assert_eq!(button["payload"]["session_id"], "two");
    assert_eq!(host.timers.lock().expect("timers").len(), 2);
    host.timers.lock().expect("timers").clear();
    block_on(api::mount(&host)).expect("mount");
    assert_eq!(
        host.timers.lock().expect("timers")["nacho.ui.sidebar.undo.remove"].delay_ms,
        2_000
    );
    *host.now_ms.lock().expect("clock") += 2_000;
    assert!(find(&tree(&host), "undo-archive").is_none());
}

#[test]
fn modal_cursor_pages_and_commits_the_highlight_only_on_submit() {
    let host = FakeHost::default();
    host.seed_project("main");
    for i in 0..7 {
        let id = format!("row-{i}");
        host.seed_session_at(&id, "A long release title", i + 1, i + 1);
        host.seed_project_assignment(&id, "nacho");
    }
    host.select("row-6");
    action(&host, "open_search", Value::Null);
    assert_eq!(
        host.shortcuts.lock().expect("keys")["bindings"]
            .as_array()
            .expect("set")
            .len(),
        4
    );
    for _ in 0..6 {
        action(&host, "search_next", Value::Null);
    }
    action(&host, "search_previous", Value::Null);
    let root = tree(&host);
    let hit = find(&root, "result-thread-row-1").expect("hit");
    assert_eq!(hit["active"], true);
    assert!(
        hit["subtitle"]
            .as_str()
            .expect("subtitle")
            .contains("nacho · ")
    );
    assert_eq!(host.studio()["selected_session_id"], "row-6");
    assert!(action(&host, "search_submit", Value::Null).ok);
    assert_eq!(host.studio()["selected_session_id"], "row-1");
    assert_eq!(
        host.shortcuts.lock().expect("keys")["bindings"]
            .as_array()
            .expect("set")
            .len(),
        2
    );
}

#[test]
fn empty_search_has_one_explanation_and_no_error() {
    let host = FakeHost::default();
    host.seed_session("a", "Alpha", None);
    for modal in [false, true] {
        if modal {
            action(&host, "open_search", Value::Null);
        }
        let text = json!({"value":"not present"});
        action(&host, "set_search", text.clone());
        let response = action(&host, "search_submit", text);
        assert!(response.ok && response.message.is_none());
        let output = render(&host);
        assert_eq!(output.matches("No matching threads").count(), 1);
        assert_eq!(output.matches("rail-search-clear").count(), 1);
        action(&host, "clear_search", Value::Null);
        assert_eq!(host.studio()["search_query"], "");
    }
}

#[test]
fn rename_cancel_discards_edits_and_reopens_with_fresh_field() {
    let host = FakeHost::default();
    host.seed_session("row", "Original", None);
    let request = json!({"session_id":"row"});
    action(&host, "rename_thread", request.clone());
    let root = tree(&host);
    let dialog = &find(&root, "thread-dialog").expect("dialog")["children"][0]["children"];
    assert_eq!(dialog[0]["children"][1]["tooltip"], "Close");
    assert_eq!(dialog[2]["children"][0]["label"], "Cancel");
    assert_eq!(dialog[2]["children"][1]["label"], "Save");
    action(&host, "close_modal", Value::Null);
    action(&host, "rename_thread", request);
    let root = tree(&host);
    let reopened = &find(&root, "thread-dialog").expect("dialog")["children"][0]["children"][1];
    assert_ne!(dialog[1]["field_id"], reopened["field_id"]);
    assert_eq!(reopened["value"], "Original");
    assert!(action(&host, "save_title", json!({"value":"Revised"})).ok);
    assert!(render(&host).contains("Revised"));
}

#[test]
fn undo_reopens_the_active_thread_unless_navigation_superseded_it() {
    let host = FakeHost::default();
    host.seed_session("a", "First", None);
    host.seed_session("b", "Second", None);
    for (next, expected) in [(None, Some("a")), (Some("b"), Some("b")), (Some(""), None)] {
        host.select("a");
        action(&host, "archive_session", json!({"session_id":"a"}));
        let root = tree(&host);
        let undo = find(&root, "undo-archive").expect("undo")["payload"].clone();
        match next {
            Some("") => {
                action(&host, "new_thread", Value::Null);
            }
            Some(id) => host.select(id),
            None => (),
        }
        assert!(action(&host, "undo_archive", undo).ok);
        assert_eq!(host.studio()["selected_session_id"], json!(expected));
    }
}

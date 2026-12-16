use super::*;

fn register_rooms_view(host: &FakeHost) {
    host.set_active(BTreeMap::from([("ext-a".to_owned(), json!("Active"))]));
    call_shell(
        host,
        "register_view",
        json!({
            "id": "rooms",
            "plugin_id": "ext-a",
            "title": "Rooms",
            "icon": "message-square",
            "slot": "view:rooms",
            "order": 50
        }),
    );
}

#[test]
fn set_view_remembers_the_view_it_replaces_only_when_the_view_changes() {
    let host = FakeHost::default();
    action(&host, "set_view", json!({ "view": "settings" }));
    assert_eq!(host.previous_view(), json!("chat"));
    action(&host, "set_view", json!({ "view": "settings" }));
    assert_eq!(host.previous_view(), json!("chat"));
    action(&host, "set_view", json!({ "view": "plugins" }));
    assert_eq!(host.previous_view(), json!("settings"));
}

#[test]
fn back_returns_to_a_registered_plugin_view_and_clears_it() {
    let host = FakeHost::default();
    register_rooms_view(&host);
    action(&host, "set_view", json!({ "view": "rooms" }));
    action(&host, "set_view", json!({ "view": "settings" }));
    let response = action(&host, "back", Value::Null);
    assert!(response.ok);
    assert_eq!(host.studio()["active_view"], "rooms");
    assert!(host.previous_view().is_null());
    assert_eq!(host.emitted().last(), Some(&topics::UI_UPDATED.to_owned()));
}

#[test]
fn back_falls_back_to_chat_without_a_valid_previous_view() {
    let host = FakeHost::default();
    action(&host, "set_view", json!({ "view": "plugins" }));
    action(&host, "back", Value::Null);
    assert_eq!(host.studio()["active_view"], "chat");

    let response = action(&host, "back", Value::Null);
    assert!(response.ok);
    assert_eq!(host.studio()["active_view"], "chat");

    register_rooms_view(&host);
    action(&host, "set_view", json!({ "view": "rooms" }));
    action(&host, "set_view", json!({ "view": "settings" }));
    host.set_active(BTreeMap::new());
    action(&host, "back", Value::Null);
    assert_eq!(host.studio()["active_view"], "chat");
    assert!(host.previous_view().is_null());
}

#[test]
fn back_treats_a_previous_view_equal_to_the_current_one_as_invalid() {
    let host = FakeHost::default();
    register_rooms_view(&host);
    action(&host, "set_view", json!({ "view": "rooms" }));
    action(&host, "set_view", json!({ "view": "settings" }));
    host.set_direct_view("rooms");
    action(&host, "back", Value::Null);
    assert_eq!(host.studio()["active_view"], "chat");
    assert!(host.previous_view().is_null());
}

fn pending_notice(host: &FakeHost) -> Result<(), HostError> {
    let mut studio = block_on(crate::state::load(host))?;
    studio.status_banner = Some("Check the field".into());
    studio.selected_file = Some("notes".into());
    studio.preferences.insert("artwork".into(), json!(false));
    block_on(crate::state::save(host, &studio))
}

#[test]
fn notices_belong_to_the_current_view_tab_and_thread() {
    let host = FakeHost::default();
    let settings = json!({"view":"settings","tab":"agents"});
    action(&host, "set_view", settings.clone());
    pending_notice(&host).unwrap();
    action(&host, "set_view", settings);
    action(&host, "close_drawer", Value::Null);
    assert_eq!(host.studio()["drawer"], "changes");
    assert_eq!(host.studio()["status_banner"], "Check the field");
    action(
        &host,
        "set_view",
        json!({"view":"settings","tab":"appearance"}),
    );
    assert!(host.studio()["status_banner"].is_null());
    pending_notice(&host).unwrap();
    action(&host, "set_view", json!({"view":"plugins"}));
    assert!(host.studio()["status_banner"].is_null());
    pending_notice(&host).unwrap();
    action(&host, "back", Value::Null);
    assert_eq!(host.studio()["active_view"], "settings");
    assert!(host.studio()["status_banner"].is_null());
    pending_notice(&host).unwrap();
    action(&host, "toggle_panel", Value::Null);
    assert!(host.studio()["status_banner"].is_null());
    pending_notice(&host).unwrap();
    action(&host, "select_session", json!({"session_id":"next"}));
    assert!(host.studio()["status_banner"].is_null());
    assert!(host.studio()["selected_file"].is_null());
    assert_eq!(host.studio()["artwork"], false);
}

#[test]
fn inactive_or_failed_view_falls_back_once_without_reopening_on_reactivation() {
    for inactive in [false, true] {
        let host = FakeHost::default();
        register_rooms_view(&host);
        action(&host, "set_view", json!({"view":"rooms"}));
        pending_notice(&host).unwrap();
        if inactive {
            host.set_active(BTreeMap::new());
        }
        let root = call_shell(&host, "render_ui", Value::Null);
        assert_eq!(
            root["root"]["children"][0]["style"]["key"],
            "shell-stage-chat"
        );
        assert_eq!(host.studio()["active_view"], "chat");
        assert!(host.previous_view().is_null());
        assert!(host.studio()["selected_file"].is_null());
        assert!(host.studio()["status_banner"].is_null());
        register_rooms_view(&host);
        assert_eq!(host.studio()["active_view"], "chat");
    }
}

#[test]
fn unregister_prunes_active_and_previous_routes_even_before_a_render() {
    let host = FakeHost::default();
    for active in [true, false] {
        register_rooms_view(&host);
        action(&host, "set_view", json!({"view":"rooms"}));
        if !active {
            action(&host, "set_view", json!({"view":"settings"}));
        }
        pending_notice(&host).unwrap();
        call_shell(&host, "unregister_plugin", json!({"plugin_id":"ext-a"}));
        assert_eq!(
            host.studio()["active_view"],
            if active { "chat" } else { "settings" }
        );
        assert_eq!(host.studio()["status_banner"].is_null(), active);
        assert!(host.previous_view().is_null());
    }
}

#[test]
fn back_does_not_revive_focus_and_sidebar_shortcut_reveals_the_rail() {
    let host = FakeHost::default();
    action(&host, "toggle_focus", Value::Null);
    action(&host, "toggle_sidebar", Value::Null);
    assert_eq!(host.studio()["sidebar_open"], true);
    assert!(host.studio()["focus"].is_null());
    action(&host, "toggle_focus", Value::Null);
    action(&host, "set_view", json!({"view":"settings"}));
    action(&host, "back", Value::Null);
    assert!(host.studio()["focus"].is_null());
    assert_eq!(host.studio()["drawer"], "changes");
}

#[test]
fn navigate_back_and_forward_round_trip_subagents_views_and_tabs() {
    let host = FakeHost::default();
    action(&host, "select_session", json!({"session_id": "parent-1"}));
    action(&host, "select_session", json!({"session_id": "subagent-1"}));

    assert_eq!(host.studio()["selected_session_id"], "subagent-1");
    assert_eq!(action(&host, "navigate_back", Value::Null).data["navigated"], true);
    assert_eq!(host.studio()["selected_session_id"], "parent-1");

    assert_eq!(action(&host, "navigate_forward", Value::Null).data["navigated"], true);
    assert_eq!(host.studio()["selected_session_id"], "subagent-1");

    assert_eq!(action(&host, "navigate_back", Value::Null).data["navigated"], true);
    assert_eq!(host.studio()["selected_session_id"], "parent-1");

    action(&host, "set_view", json!({"view": "settings", "tab": "agents"}));
    action(&host, "set_view", json!({"view": "settings", "tab": "appearance"}));
    assert_eq!(action(&host, "navigate_forward", Value::Null).data["navigated"], false);

    assert_eq!(action(&host, "navigate_back", Value::Null).data["navigated"], true);
    assert_eq!(host.studio()["active_view"], "settings");
    assert_eq!(host.studio()["settings_tab"], "agents");

    assert_eq!(action(&host, "navigate_back", Value::Null).data["navigated"], true);
    assert_eq!(host.studio()["active_view"], "chat");
    assert_eq!(host.studio()["selected_session_id"], "parent-1");
}

#[test]
fn navigate_history_skips_unregistered_views_and_captures_external_mutations() {
    let host = FakeHost::default();
    register_rooms_view(&host);
    action(&host, "select_session", json!({"session_id": "thread-a"}));
    action(&host, "set_view", json!({"view": "rooms"}));
    action(&host, "set_view", json!({"view": "settings", "tab": "agents"}));

    let mut studio = block_on(crate::state::load(&host)).unwrap();
    studio.settings_tab = "updates".to_owned();
    block_on(crate::state::save(&host, &studio)).unwrap();

    call_shell(&host, "unregister_plugin", json!({"plugin_id": "ext-a"}));

    assert_eq!(action(&host, "navigate_back", Value::Null).data["navigated"], true);
    assert_eq!(host.studio()["active_view"], "settings");
    assert_eq!(host.studio()["settings_tab"], "agents");

    assert_eq!(action(&host, "navigate_back", Value::Null).data["navigated"], true);
    assert_eq!(host.studio()["active_view"], "chat");
    assert_eq!(host.studio()["selected_session_id"], "thread-a");
}

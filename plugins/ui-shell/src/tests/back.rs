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

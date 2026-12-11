use nacho_contracts::ui::{DropdownItem, DropdownTriggerStyle, MenuPlacement, UiNode};
use serde_json::json;

use super::{FakeHost, block_on};

fn profile_items(host: &FakeHost) -> Option<Vec<DropdownItem>> {
    let surface = block_on(crate::render::surface(host)).ok()?;
    let UiNode::Box { mut children, .. } = surface.root else {
        return None;
    };
    let Some(UiNode::Box {
        children: mut dock, ..
    }) = children.pop()
    else {
        return None;
    };
    assert!(matches!(children.last(), Some(UiNode::Scroll { .. })));
    assert_eq!(dock.len(), 1);
    let Some(UiNode::Dropdown {
        placement: MenuPlacement::Top,
        trigger_style: DropdownTriggerStyle::Profile,
        items,
        ..
    }) = dock.pop()
    else {
        return None;
    };
    Some(items)
}

#[test]
fn expanded_sidebar_ends_in_one_profile_trigger_with_all_destinations() {
    let host = FakeHost {
        updates: 3,
        ..Default::default()
    };
    let items = profile_items(&host).expect("profile drop-up");
    for (label, tab) in [
        ("Settings", "appearance"),
        ("Agents & compute", "agents"),
        ("Execution runtime", "runtimes"),
        ("Account", "accounts"),
    ] {
        let item = items
            .iter()
            .find(|item| item.label == label)
            .expect("settings link");
        assert_eq!(item.service, "service.ui.shell");
        assert_eq!(item.action_id, "set_view");
        assert_eq!(item.payload, json!({"view": "settings", "tab": tab}));
    }
    let plugins = items
        .iter()
        .find(|item| item.label == "Plugins")
        .expect("plugins");
    assert_eq!(plugins.badge.as_deref(), Some("3"));
    assert_eq!(plugins.payload, json!({"view": "plugins"}));
    let theme = items
        .iter()
        .find(|item| item.label == "Day mode")
        .expect("theme");
    assert_eq!(theme.icon.as_deref(), Some("sun"));
    assert_eq!(theme.service, "service.ui.theme");
    assert_eq!(theme.action_id, "toggle_mode");
}

#[test]
fn profile_tracks_active_tab_and_hides_empty_badge() {
    let host = FakeHost::default();
    host.store.lock().expect("store").insert(
        ("ui_state".into(), "studio".into()),
        json!({"theme_mode": "light", "active_view": "settings", "settings_tab": "agents"}),
    );
    let items = profile_items(&host).expect("profile drop-up");
    let selected: Vec<_> = items
        .iter()
        .filter(|item| item.active)
        .map(|item| item.label.as_str())
        .collect();
    assert_eq!(selected, ["Agents & compute"]);
    assert!(
        items
            .iter()
            .any(|item| item.label == "Plugins" && item.badge.is_none())
    );
    assert!(
        items
            .iter()
            .any(|item| item.label == "Night mode" && item.icon.as_deref() == Some("moon"))
    );
}

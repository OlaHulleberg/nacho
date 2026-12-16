use nacho_contracts::ui::{
    DropdownItem, DropdownTriggerStyle, MenuDivider, MenuPlacement, UiNode, UiTone,
};
use serde_json::{Value, json};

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

fn account_fixture(status: &str) -> Value {
    json!({
        "accounts": [{
            "id": "directory",
            "plugin_id": "nacho.account.directory",
            "service": "service.account.directory",
            "label": "Directory",
            "icon": "user",
            "status": status,
            "identity": (status == "signed_in").then_some("Workspace member"),
            "detail": null,
            "sign_in_action": "sign_in",
            "sign_out_action": "sign_out"
        }],
        "primary_id": "directory"
    })
}

fn assert_no_clutter(items: &[DropdownItem]) {
    let removed_labels = [
        "Account",
        "Day mode",
        "Night mode",
        "Execution runtime",
        "Agents & compute",
        "Plugins",
    ];
    let removed_groups = ["Preferences", "Profile", "Workspace"];
    for item in items {
        assert!(
            !removed_labels.contains(&item.label.as_str()),
            "unexpected item {}",
            item.label
        );
        if let Some(group) = item.group.as_deref() {
            assert!(!removed_groups.contains(&group), "unexpected group {group}");
        }
    }
}

#[test]
fn expanded_sidebar_profile_menu_has_settings_dynamic_views_and_sign_out() {
    let host = FakeHost::default();
    host.seed_shell_view("usage", "Usage", "bar-chart-2", Some("Token usage"));
    host.seed_shell_view("plugins", "Plugins", "puzzle", None);
    host.seed_accounts(account_fixture("signed_in"));
    let items = profile_items(&host).expect("profile drop-up");
    assert_no_clutter(&items);
    let labels: Vec<_> = items.iter().map(|item| item.label.as_str()).collect();
    assert_eq!(labels, ["Settings", "Usage", "Sign out of Directory"]);

    assert_eq!(items[0].service, "service.ui.shell");
    assert_eq!(items[0].action_id, "set_view");
    assert_eq!(
        items[0].payload,
        json!({"view": "settings", "tab": "appearance"})
    );
    assert_eq!(items[0].divider, MenuDivider::None);

    assert_eq!(items[1].id, "nav-usage");
    assert_eq!(items[1].subtitle.as_deref(), Some("Token usage"));
    assert_eq!(items[1].payload, json!({"view": "usage"}));
    assert_eq!(items[1].divider, MenuDivider::None);

    assert_eq!(items[2].id, "account-signout-directory");
    assert_eq!(items[2].divider, MenuDivider::Before);
    assert_eq!(items[2].tone, UiTone::Danger);
    assert!(items[2].group.is_none());
}

#[test]
fn profile_menu_supports_sign_in_active_views_and_clean_degradation() {
    let host = FakeHost::default();
    host.seed_accounts(account_fixture("signed_out"));
    host.store.lock().expect("store").insert(
        ("ui_state".into(), "studio".into()),
        json!({"theme_mode": "light", "active_view": "settings", "settings_tab": "agents"}),
    );
    let items = profile_items(&host).expect("profile drop-up");
    assert_no_clutter(&items);
    let labels: Vec<_> = items.iter().map(|item| item.label.as_str()).collect();
    assert_eq!(labels, ["Settings", "Sign in to Directory"]);
    assert!(items[0].active);
    assert_eq!(items[1].divider, MenuDivider::Before);
    assert!(items[1].group.is_none());

    host.seed_shell_view("usage", "Usage", "bar-chart-2", None);
    host.store.lock().expect("store").insert(
        ("ui_state".into(), "studio".into()),
        json!({"theme_mode": "dark", "active_view": "usage"}),
    );
    let with_usage = profile_items(&host).expect("profile drop-up");
    let active: Vec<_> = with_usage
        .iter()
        .filter(|item| item.active)
        .map(|item| item.label.as_str())
        .collect();
    assert_eq!(active, ["Usage"]);
}

#[test]
fn integration_accounts_stay_out_of_sidebar_profile_dock() {
    let host = FakeHost::default();
    host.seed_accounts(json!({
        "accounts": [
            {
                "id": "scm",
                "plugin_id": "nacho.scm",
                "service": "service.scm",
                "label": "SCM",
                "icon": "git-branch",
                "scope": "integration",
                "status": "signed_in",
                "identity": "octo",
                "sign_in_action": "sign_in",
                "sign_out_action": "sign_out"
            }
        ],
        "primary_id": null
    }));
    let items = profile_items(&host).expect("profile drop-up");
    let labels: Vec<_> = items.iter().map(|item| item.label.as_str()).collect();
    assert_eq!(labels, ["Settings"]);
}

#[test]
fn sign_out_requires_confirmation_dialog_before_forwarding_to_provider() {
    let host = FakeHost::default();
    host.seed_accounts(account_fixture("signed_in"));
    let items = profile_items(&host).expect("profile drop-up");
    let sign_out = items
        .iter()
        .find(|item| item.id == "account-signout-directory")
        .expect("sign out item");
    assert_eq!(sign_out.service, super::SERVICE);
    assert_eq!(sign_out.action_id, "request_sign_out");

    let requested = super::action(&host, "request_sign_out", sign_out.payload.clone());
    assert!(requested.ok);
    let dialog = super::render(&host);
    assert!(dialog.contains("account-signout-dialog"));
    assert!(dialog.contains("Sign out of Directory?"));
    assert!(dialog.contains("confirm_sign_out"));
    assert!(dialog.contains("cancel_sign_out"));

    let cancelled = super::action(&host, "cancel_sign_out", Value::Null);
    assert!(cancelled.ok);
    assert!(!super::render(&host).contains("account-signout-dialog"));

    assert!(super::action(&host, "request_sign_out", sign_out.payload.clone()).ok);
    let _ = super::action(&host, "confirm_sign_out", Value::Null);
    assert!(!super::render(&host).contains("account-signout-dialog"));
}

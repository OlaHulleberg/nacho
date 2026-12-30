use nacho_contracts::accounts::{AccountProvider, AccountScope, AccountStatus, ListAccountsRes};
use nacho_contracts::ui::{
    Align, AnimationEasing, AnimationKind, AnimationSpec, ButtonVariant, DropdownItem,
    DropdownTriggerStyle, MenuDivider, MenuPlacement, NodeStyle, UiNode, UiTone,
};
use serde_json::{Value, json};

use super::ShellViewExt;
use crate::manifest::ID;
use crate::nodes;
use crate::runtime::{self, RuntimeView};
use crate::state::StudioState;

pub(super) fn dock(
    studio: &StudioState,
    runtimes: &RuntimeView,
    accounts: &ListAccountsRes,
    views: &[ShellViewExt],
) -> UiNode {
    let expanded = studio.sidebar_open;
    let (title, subtitle, tone) = profile_summary(runtimes, accounts);
    let mut settings = menu_item("settings", "Settings", "sliders-horizontal");
    let in_devices = studio.active_view == "settings"
        && matches!(studio.settings_tab.as_str(), "account" | "devices");
    settings.active = studio.active_view == "settings" && !in_devices;
    settings.payload = json!({"view":"settings","tab":"general"});
    let mut items = vec![settings, devices(studio)];
    add_views(&mut items, studio, views);
    add_account_items(&mut items, accounts, true);
    let trigger = UiNode::Dropdown {
        id: "sidebar-profile-menu".to_owned(),
        label: if expanded { title } else { String::new() },
        subtitle: expanded.then_some(subtitle),
        icon: None,
        avatar: Some("nacho-logo".to_owned()),
        status_tone: Some(tone),
        variant: ButtonVariant::Ghost,
        trigger_style: DropdownTriggerStyle::Profile,
        placement: MenuPlacement::Top,
        menu_animation: Some(AnimationSpec {
            kind: AnimationKind::SlideUp,
            duration_ms: 140,
            easing: AnimationEasing::EaseOut,
            repeat: false,
            live: false,
        }),
        items,
        side_panel: None,
        search_placeholder: None,
        header_action: None,
        rail_actions: Vec::new(),
        on_open_action: None,
    };
    nodes::boxed(
        NodeStyle {
            padding_x: expanded.then_some(8),
            padding_y: Some(8),
            align: (!expanded).then_some(Align::Center),
            ..NodeStyle::default()
        },
        vec![trigger],
    )
}

fn devices(studio: &StudioState) -> DropdownItem {
    let mut item = menu_item("devices", "Account & Devices", "monitor-smartphone");
    item.payload = json!({"view":"settings","tab":"account"});
    item.active = studio.active_view == "settings"
        && matches!(studio.settings_tab.as_str(), "account" | "devices");
    item
}

fn primary_account(accounts: &ListAccountsRes) -> Option<&AccountProvider> {
    accounts
        .primary_id
        .as_deref()
        .and_then(|id| {
            accounts
                .accounts
                .iter()
                .find(|acc| acc.id == id && acc.scope == AccountScope::Workspace)
        })
        .or_else(|| {
            accounts.accounts.iter().find(|acc| {
                acc.scope == AccountScope::Workspace && acc.status == AccountStatus::SignedIn
            })
        })
        .or_else(|| {
            accounts
                .accounts
                .iter()
                .find(|acc| acc.scope == AccountScope::Workspace)
        })
}

pub(super) fn profile_summary(
    runtimes: &RuntimeView,
    accounts: &ListAccountsRes,
) -> (String, String, UiTone) {
    let target = runtimes.default_target();
    let fallback_sub = runtime::footer_label(&target);
    let fallback_tone = runtime::status_tone(&target);
    let Some(account) = primary_account(accounts) else {
        return ("Nacho Studio".to_owned(), fallback_sub, fallback_tone);
    };
    match account.status {
        AccountStatus::SignedIn => (
            account.label.clone(),
            "Connected".to_owned(),
            UiTone::Success,
        ),
        AccountStatus::SigningIn => (
            account.label.clone(),
            "Signing in...".to_owned(),
            UiTone::Warning,
        ),
        AccountStatus::Error => (
            account.label.clone(),
            account
                .detail
                .clone()
                .unwrap_or_else(|| "Account error".to_owned()),
            UiTone::Danger,
        ),
        AccountStatus::SignedOut => (
            "Local Workspace".to_owned(),
            "Not signed in".to_owned(),
            UiTone::Muted,
        ),
    }
}

fn account_menu_item(provider: &AccountProvider) -> Option<DropdownItem> {
    match provider.status {
        AccountStatus::SignedIn => {
            let action = provider.sign_out_action.as_deref()?;
            let sub = provider.identity.as_deref().unwrap_or("Disconnect account");
            Some(DropdownItem {
                id: format!("account-signout-{}", provider.id),
                label: format!("Sign out of {}", provider.label),
                subtitle: Some(sub.to_owned()),
                icon: Some("log-out".to_owned()),
                badge: None,
                group: None,
                group_icon: None,
                subgroup: None,
                subgroup_icon: None,
                detail: None,
                divider: MenuDivider::None,
                active: false,
                disabled: false,
                tone: UiTone::Danger,
                service: crate::manifest::SERVICE.to_owned(),
                plugin_id: ID.to_owned(),
                action_id: "request_sign_out".to_owned(),
                payload: json!({
                    "provider_id": provider.id,
                    "label": provider.label,
                    "identity": provider.identity,
                    "service": provider.service,
                    "plugin_id": provider.plugin_id,
                    "action_id": action,
                }),
                pin: None,
            })
        }
        AccountStatus::SignedOut | AccountStatus::Error | AccountStatus::SigningIn => {
            account_sign_in_item(provider)
        }
    }
}

fn account_sign_in_item(provider: &AccountProvider) -> Option<DropdownItem> {
    let action = provider.sign_in_action.as_deref()?;
    let connecting = provider.status == AccountStatus::SigningIn;
    let label = if connecting {
        format!("Connecting {}...", provider.label)
    } else {
        format!("Sign in to {}", provider.label)
    };
    Some(DropdownItem {
        id: format!("account-signin-{}", provider.id),
        label,
        subtitle: provider
            .detail
            .clone()
            .or_else(|| Some("Connect account".to_owned())),
        icon: Some(
            if connecting {
                "loader-circle"
            } else {
                "log-in"
            }
            .to_owned(),
        ),
        badge: None,
        group: None,
        group_icon: None,
        subgroup: None,
        subgroup_icon: None,
        detail: None,
        divider: MenuDivider::None,
        active: false,
        disabled: connecting,
        tone: UiTone::Accent,
        service: provider.service.clone(),
        plugin_id: provider.plugin_id.clone(),
        action_id: action.to_owned(),
        payload: Value::Null,
        pin: None,
    })
}

pub(super) fn drawer_items(
    studio: &StudioState,
    accounts: &ListAccountsRes,
    views: &[ShellViewExt],
    updates: u64,
    desktop: bool,
) -> Vec<DropdownItem> {
    let mut projects = menu_item("workspaces", "Workspaces", "folder");
    projects.payload = json!({"view":"settings","tab":"workspaces"});
    let mut customize = menu_item("plugins", "Customize", "puzzle");
    customize.active = studio.active_view == "plugins";
    customize.badge = (updates > 0).then(|| updates.to_string());
    let mut items = vec![projects, customize];
    if desktop {
        items.push(devices(studio));
    }
    add_views(&mut items, studio, views);
    add_account_items(&mut items, accounts, desktop);
    items
}

fn add_views(items: &mut Vec<DropdownItem>, studio: &StudioState, views: &[ShellViewExt]) {
    for view in views {
        if view.id.trim().is_empty()
            || view.title.trim().is_empty()
            || matches!(view.id.as_str(), "chat" | "settings" | "plugins")
        {
            continue;
        }
        let mut item = menu_item(&view.id, &view.title, &view.icon);
        item.subtitle.clone_from(&view.subtitle);
        item.active = studio.active_view == view.id;
        items.push(item);
    }
}

fn add_account_items(
    items: &mut Vec<DropdownItem>,
    accounts: &ListAccountsRes,
    include_sign_out: bool,
) {
    let mut account_items = accounts
        .accounts
        .iter()
        .filter(|acc| acc.scope == AccountScope::Workspace)
        .filter(|acc| include_sign_out || acc.status != AccountStatus::SignedIn)
        .filter_map(account_menu_item);
    if let Some(mut first) = account_items.next() {
        first.divider = MenuDivider::Before;
        items.push(first);
        items.extend(account_items);
    }
}

fn menu_item(id: &str, label: &str, icon: &str) -> DropdownItem {
    DropdownItem {
        id: format!("nav-{id}"),
        label: label.to_owned(),
        subtitle: None,
        icon: Some(icon.to_owned()),
        badge: None,
        group: None,
        group_icon: None,
        subgroup: None,
        subgroup_icon: None,
        detail: None,
        divider: MenuDivider::None,
        active: false,
        disabled: false,
        tone: UiTone::Default,
        service: "service.ui.shell".to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "set_view".to_owned(),
        payload: json!({"view": id}),
        pin: None,
    }
}

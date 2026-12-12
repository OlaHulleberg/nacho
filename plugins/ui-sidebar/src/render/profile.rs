use nacho_contracts::accounts::{AccountProvider, AccountStatus, ListAccountsRes};
use nacho_contracts::ui::{
    Align, AnimationEasing, AnimationKind, AnimationSpec, BorderSide, ButtonVariant, DropdownItem,
    DropdownTriggerStyle, MenuDivider, MenuPlacement, NodeStyle, UiNode, UiTone,
};
use serde_json::{Value, json};

use super::ShellViewExt;
use crate::manifest::ID;
use crate::nodes::{self, Action};
use crate::runtime::{self, RuntimeView};
use crate::state::StudioState;

pub(super) fn dock(
    studio: &StudioState,
    runtimes: &RuntimeView,
    accounts: &ListAccountsRes,
    views: &[ShellViewExt],
    updates: u64,
) -> UiNode {
    let expanded = studio.sidebar_open;
    let (title, subtitle, tone) = profile_summary(runtimes, accounts);
    let mut items = menu_items(studio, views, updates);
    items.extend(accounts.accounts.iter().filter_map(account_menu_item));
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
            border: Some(BorderSide::Top),
            ..NodeStyle::default()
        },
        vec![trigger],
    )
}

fn primary_account(accounts: &ListAccountsRes) -> Option<&AccountProvider> {
    accounts
        .primary_id
        .as_deref()
        .and_then(|id| accounts.accounts.iter().find(|acc| acc.id == id))
        .or_else(|| {
            accounts
                .accounts
                .iter()
                .find(|acc| acc.status == AccountStatus::SignedIn)
        })
        .or_else(|| accounts.accounts.first())
}

fn profile_summary(runtimes: &RuntimeView, accounts: &ListAccountsRes) -> (String, String, UiTone) {
    let target = runtimes.default_target();
    let fallback_sub = runtime::footer_label(&target);
    let fallback_tone = runtime::status_tone(&target);
    let Some(account) = primary_account(accounts) else {
        return ("Nacho Studio".to_owned(), fallback_sub, fallback_tone);
    };
    match account.status {
        AccountStatus::SignedIn => {
            let title = account
                .identity
                .clone()
                .filter(|id| !id.trim().is_empty())
                .unwrap_or_else(|| account.label.clone());
            let sub = format!("{} · Signed in", account.label);
            (title, sub, UiTone::Success)
        }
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
                group: Some("Profile".to_owned()),
                group_icon: None,
                subgroup: None,
                subgroup_icon: None,
                divider: MenuDivider::None,
                active: false,
                disabled: false,
                tone: UiTone::Danger,
                service: provider.service.clone(),
                plugin_id: provider.plugin_id.clone(),
                action_id: action.to_owned(),
                payload: Value::Null,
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
        group: Some("Profile".to_owned()),
        group_icon: None,
        subgroup: None,
        subgroup_icon: None,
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

struct Destination {
    id: &'static str,
    label: &'static str,
    icon: &'static str,
    tab: Option<&'static str>,
}

const SETTINGS: Destination = Destination {
    id: "settings",
    label: "Settings",
    icon: "sliders-horizontal",
    tab: Some("appearance"),
};
const AGENTS: Destination = Destination {
    id: "agents",
    label: "Agents & compute",
    icon: "cpu",
    tab: Some("agents"),
};
const PLUGINS: Destination = Destination {
    id: "plugins",
    label: "Plugins",
    icon: "puzzle",
    tab: None,
};

impl Destination {
    fn payload(&self) -> Value {
        match self.tab {
            Some(tab) => json!({"view": "settings", "tab": tab}),
            None => json!({"view": self.id}),
        }
    }

    fn item(&self, studio: &StudioState, group: &str) -> DropdownItem {
        let active = match self.tab {
            Some(tab) => studio.active_view == "settings" && studio.settings_tab == tab,
            None => studio.active_view == self.id,
        };
        let mut item = menu_item(self.id, self.label, self.icon, group);
        item.active = active;
        item.payload = self.payload();
        item
    }

    fn shortcut(&self) -> UiNode {
        Action::new(
            &format!("compact-{}", self.icon),
            "service.ui.shell",
            "set_view",
        )
        .icon(self.icon)
        .tooltip(self.label)
        .variant(ButtonVariant::Icon)
        .payload(self.payload())
        .build()
    }
}

fn theme_choice(studio: &StudioState) -> (&'static str, &'static str) {
    if studio.is_dark() {
        ("Day", "sun")
    } else {
        ("Night", "moon")
    }
}

pub(super) fn compact_actions(studio: &StudioState) -> UiNode {
    let (mode, icon) = theme_choice(studio);
    let theme = Action::new("sidebar-theme", "service.ui.theme", "toggle_mode")
        .icon(icon)
        .tooltip(&format!("Switch to {mode}"))
        .variant(ButtonVariant::Icon)
        .build();
    nodes::boxed(
        NodeStyle {
            padding_x: Some(6),
            padding_y: Some(8),
            gap: Some(2),
            border: Some(BorderSide::Top),
            ..NodeStyle::default()
        },
        vec![
            AGENTS.shortcut(),
            PLUGINS.shortcut(),
            SETTINGS.shortcut(),
            theme,
        ],
    )
}

fn menu_items(studio: &StudioState, views: &[ShellViewExt], updates: u64) -> Vec<DropdownItem> {
    let mut plugins = PLUGINS.item(studio, "Workspace");
    plugins.badge = (updates > 0).then(|| updates.to_string());
    let mut items = vec![
        SETTINGS.item(studio, "Workspace"),
        AGENTS.item(studio, "Workspace"),
        plugins,
    ];
    for view in views {
        if matches!(view.id.as_str(), "chat" | "settings" | "plugins") {
            continue;
        }
        let mut item = menu_item(&view.id, &view.title, &view.icon, "Workspace");
        item.subtitle.clone_from(&view.subtitle);
        item.active = studio.active_view == view.id;
        items.push(item);
    }
    let (mode, icon) = theme_choice(studio);
    let mut theme = menu_item("theme", &format!("{mode} mode"), icon, "Preferences");
    theme.id = "rail-theme".to_owned();
    theme.service = "service.ui.theme".to_owned();
    theme.action_id = "toggle_mode".to_owned();
    theme.payload = Value::Null;
    theme.divider = MenuDivider::Before;
    items.push(theme);
    let runtime = Destination {
        id: "runtime",
        label: "Execution runtime",
        icon: "laptop",
        tab: Some("runtimes"),
    };
    items.push(runtime.item(studio, "Preferences"));
    let account = Destination {
        id: "account",
        label: "Account",
        icon: "user",
        tab: Some("accounts"),
    };
    let mut item = account.item(studio, "Profile");
    item.divider = MenuDivider::Before;
    items.push(item);
    items
}

fn menu_item(id: &str, label: &str, icon: &str, group: &str) -> DropdownItem {
    DropdownItem {
        id: format!("nav-{id}"),
        label: label.to_owned(),
        subtitle: None,
        icon: Some(icon.to_owned()),
        badge: None,
        group: Some(group.to_owned()),
        group_icon: None,
        subgroup: None,
        subgroup_icon: None,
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

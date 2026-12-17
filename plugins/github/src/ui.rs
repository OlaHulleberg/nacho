use nacho_contracts::github::GithubConfig;
use nacho_contracts::services;
use nacho_contracts::ui::{
    Axis, BorderSide, ButtonVariant, DropdownItem, DropdownTriggerStyle, MenuDivider,
    MenuPlacement, NodeStyle, SurfaceBg, TextSize, UiNode, UiSurface, UiTone,
};
use serde_json::{Value, json};

use crate::client;
use crate::host::{Host, HostError, call_void, encode};
use crate::manifest::ID;
use crate::store;
use crate::write::{self, WritePolicy};

const UI_SHELL: &str = "service.ui.shell";
const SETTINGS_ID: &str = "github";
const SETTINGS_SLOT: &str = "settings:github";
const SETTINGS_SURFACE: &str = "nacho.github.settings";

pub(crate) async fn register<H: Host>(host: &H) {
    let section = json!({
        "id": SETTINGS_ID,
        "plugin_id": ID,
        "label": "GitHub",
        "icon": "github",
        "slot": SETTINGS_SLOT,
        "order": 35
    });
    let _ = call_void(host, UI_SHELL, "register_settings_section", &section).await;
    let provider = json!({
        "id": "nacho.github.settings",
        "plugin_id": ID,
        "service": services::GITHUB,
        "slot": SETTINGS_SLOT,
        "priority": 100,
        "scoped_invalidation": true
    });
    let _ = call_void(host, UI_SHELL, "register_slot_provider", &provider).await;
}

pub(crate) async fn unregister<H: Host>(host: &H) {
    let _ = call_void(
        host,
        UI_SHELL,
        "unregister_plugin",
        &json!({ "plugin_id": ID }),
    )
    .await;
}

pub(crate) async fn render<H: Host>(host: &H, input: Value) -> Result<Value, HostError> {
    let slot = input
        .get("slot")
        .and_then(Value::as_str)
        .unwrap_or(SETTINGS_SLOT);
    match slot {
        SETTINGS_SLOT => encode(&surface(SETTINGS_SURFACE, settings_page(host).await?)),
        _ => Ok(Value::Null),
    }
}

fn surface(id: &str, root: UiNode) -> UiSurface {
    UiSurface {
        id: id.to_owned(),
        plugin_id: ID.to_owned(),
        service: services::GITHUB.to_owned(),
        priority: 100,
        root,
    }
}

fn button(id: &str, label: &str, variant: ButtonVariant, action: &str, _request_id: &str) -> UiNode {
    let payload = if action == "set_write_policy" {
        json!({ "policy": "full_access" })
    } else {
        json!({})
    };
    UiNode::ActionButton {
        id: id.to_owned(),
        label: Some(label.to_owned()),
        icon: None,
        tooltip: None,
        variant,
        service: services::GITHUB.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: action.to_owned(),
        payload,
        field_ids: Vec::new(),
        disabled: false,
        loading: false,
    }
}

async fn settings_page<H: Host>(host: &H) -> Result<UiNode, HostError> {
    let cfg = store::load_config(host).await?;
    let status = client::status_from_config(cfg.as_ref());
    let policy = write::load_policy(host).await?;
    let issue = write::load_credential_issue(host).await?.filter(|issue| {
        cfg.as_ref()
            .is_some_and(|cfg| client::config_marker(cfg) == issue.config_marker)
    });
    let pending = write::pending_requests(host).await?.len();
    let heading = column(
        4,
        vec![
            bold("GitHub", TextSize::Lg, UiTone::Default),
            text(
                "Connect a GitHub account, choose write access, and manage credentials. Full access is the default.",
                TextSize::Xs,
                UiTone::Muted,
            ),
        ],
    );
    let mut sections = vec![heading, connection_group(&status, cfg.as_ref())];
    sections.push(write_policy_group(policy, pending));
    if let Some(issue) = issue {
        sections.push(warning_card(&issue.message));
    }
    sections.push(text(
        "Credentials stay on this device and are never included in profile sync.",
        TextSize::Xs,
        UiTone::Muted,
    ));
    Ok(column(16, sections))
}

fn connection_group(
    status: &nacho_contracts::github::GithubStatusRes,
    cfg: Option<&GithubConfig>,
) -> UiNode {
    let mut rows = vec![connection_summary(status)];
    rows.push(connection_controls(status));
    rows.push(token_entry_row());
    if let Some(cfg) = cfg {
        rows.push(text(
            &format!(
                "Write-capable account required for mutations. Token fingerprint {}.",
                &client::config_marker(cfg)[..8]
            ),
            TextSize::Xs,
            UiTone::Muted,
        ));
    }
    section("Connection", rows)
}

fn connection_summary(status: &nacho_contracts::github::GithubStatusRes) -> UiNode {
    if !status.connected {
        return text("Not connected", TextSize::Sm, UiTone::Muted);
    }
    let label = format!(
        "Connected as {} ({})",
        status.account.as_deref().unwrap_or("GitHub"),
        auth_label(status.auth_mode)
    );
    column(
        2,
        vec![
            text(&label, TextSize::Sm, UiTone::Success),
            text(
                &format!("API {}", status.api_base),
                TextSize::Xs,
                UiTone::Muted,
            ),
        ],
    )
}

fn connection_controls(status: &nacho_contracts::github::GithubStatusRes) -> UiNode {
    let mut controls = vec![button(
        "github-sign-in",
        "Import gh CLI login",
        ButtonVariant::Secondary,
        "sign_in",
        "",
    )];
    if status.connected {
        controls.push(button(
            "github-sign-out",
            "Sign out",
            ButtonVariant::Ghost,
            "sign_out",
            "",
        ));
    }
    row(8, controls)
}

fn token_entry_row() -> UiNode {
    let token_input = UiNode::TextInput {
        field_id: "github-token".to_owned(),
        placeholder: "Personal access token or installation token".to_owned(),
        value: String::new(),
        icon: Some("key-round".to_owned()),
        shortcut_hint: None,
        masked: true,
        service: services::GITHUB.to_owned(),
        plugin_id: ID.to_owned(),
        submit_action: Some("configure_token".to_owned()),
    };
    let save = UiNode::ActionButton {
        id: "github-save-token".to_owned(),
        label: Some("Connect".to_owned()),
        icon: None,
        tooltip: None,
        variant: ButtonVariant::Primary,
        service: services::GITHUB.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "configure_token".to_owned(),
        payload: json!({}),
        field_ids: vec!["github-token".to_owned()],
        disabled: false,
        loading: false,
    };
    row(8, vec![grow(token_input), save])
}

fn write_policy_group(policy: WritePolicy, pending: usize) -> UiNode {
    let (_, description, _) = write_policy_meta(policy);
    let mut rows = vec![
        text(description, TextSize::Sm, UiTone::Default),
        write_policy_dropdown(policy),
        text(
            &format!("{pending} pending write approval(s)"),
            TextSize::Xs,
            UiTone::Muted,
        ),
    ];
    if policy == WritePolicy::Ask {
        rows.push(row(
            8,
            vec![button(
                "github-full-access",
                "Allow all GitHub writes",
                ButtonVariant::Primary,
                "set_write_policy",
                "",
            )],
        ));
    }
    section("Write access", rows)
}

fn write_policy_meta(policy: WritePolicy) -> (&'static str, &'static str, &'static str) {
    match policy {
        WritePolicy::FullAccess => (
            "Full access",
            "Allow all GitHub writes without prompts.",
            "shield-off",
        ),
        WritePolicy::Ask => (
            "Ask before writing",
            "Require approval before GitHub writes.",
            "shield",
        ),
    }
}

fn write_policy_dropdown(active: WritePolicy) -> UiNode {
    let (active_label, _, active_icon) = write_policy_meta(active);
    let items = [WritePolicy::FullAccess, WritePolicy::Ask]
        .into_iter()
        .map(|policy| {
            let (label, description, icon) = write_policy_meta(policy);
            DropdownItem {
                id: format!("github-write-policy-{}", policy.as_str()),
                label: label.to_owned(),
                subtitle: Some(description.to_owned()),
                icon: Some(icon.to_owned()),
                badge: None,
                group: None,
                group_icon: None,
                subgroup: None,
                subgroup_icon: None,
                detail: None,
                divider: MenuDivider::None,
                active: active == policy,
                disabled: false,
                tone: UiTone::Default,
                service: services::GITHUB.to_owned(),
                plugin_id: ID.to_owned(),
                action_id: "set_write_policy".to_owned(),
                payload: json!({ "policy": policy.as_str() }),
                pin: None,
            }
        })
        .collect();
    UiNode::Dropdown {
        id: "github-write-policy".to_owned(),
        search_placeholder: None,
        label: active_label.to_owned(),
        subtitle: None,
        icon: Some(active_icon.to_owned()),
        avatar: None,
        status_tone: None,
        variant: ButtonVariant::Secondary,
        trigger_style: DropdownTriggerStyle::Default,
        placement: MenuPlacement::Bottom,
        menu_animation: None,
        items,
        side_panel: None,
        header_action: None,
        rail_actions: Vec::new(),
        on_open_action: None,
    }
}

fn auth_label(mode: Option<nacho_contracts::github::GithubAuthMode>) -> &'static str {
    match mode {
        Some(nacho_contracts::github::GithubAuthMode::AppInstallation) => "GitHub App",
        Some(nacho_contracts::github::GithubAuthMode::GhCli) => "GitHub CLI",
        Some(nacho_contracts::github::GithubAuthMode::Token) => "Token",
        None => "unknown",
    }
}

fn warning_card(message: &str) -> UiNode {
    boxed(
        NodeStyle {
            gap: Some(6),
            padding_x: Some(10),
            padding_y: Some(10),
            radius: Some(10),
            bg: Some(SurfaceBg::DangerSoft),
            border: Some(BorderSide::All),
            ..NodeStyle::default()
        },
        vec![
            bold(
                "Connect a write-capable account",
                TextSize::Sm,
                UiTone::Danger,
            ),
            text(message, TextSize::Xs, UiTone::Danger),
        ],
    )
}

fn section(title: &str, children: Vec<UiNode>) -> UiNode {
    let mut items = vec![bold(title, TextSize::Base, UiTone::Default)];
    items.extend(children);
    boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(10),
            padding_x: Some(12),
            padding_y: Some(12),
            radius: Some(12),
            bg: Some(SurfaceBg::Card),
            border: Some(BorderSide::All),
            ..NodeStyle::default()
        },
        items,
    )
}

fn boxed(style: NodeStyle, children: Vec<UiNode>) -> UiNode {
    UiNode::Box { style, children }
}

fn column(gap: u16, children: Vec<UiNode>) -> UiNode {
    UiNode::Column { gap, children }
}

fn row(gap: u16, children: Vec<UiNode>) -> UiNode {
    UiNode::Row { gap, children }
}

fn grow(child: UiNode) -> UiNode {
    UiNode::Box {
        style: NodeStyle {
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        children: vec![child],
    }
}

fn text(value: &str, size: TextSize, tone: UiTone) -> UiNode {
    UiNode::RichText {
        value: value.to_owned(),
        size,
        tone,
        bold: false,
        mono: false,
        truncate: false,
        color: None,
        size_px: None,
        weight: None,
    }
}

fn bold(value: &str, size: TextSize, tone: UiTone) -> UiNode {
    UiNode::RichText {
        value: value.to_owned(),
        size,
        tone,
        bold: true,
        mono: false,
        truncate: false,
        color: None,
        size_px: None,
        weight: None,
    }
}

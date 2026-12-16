use nacho_contracts::github::GithubConfig;
use nacho_contracts::services;
use nacho_contracts::ui::{
    Axis, BorderSide, ButtonVariant, DropdownItem, DropdownTriggerStyle, MenuDivider,
    MenuPlacement, NodeStyle, SurfaceBg, TextSize, UiNode, UiSurface, UiTone,
};
use serde_json::{Value, json};

use crate::client;
use crate::host::{Host, HostError, call_json, call_void, encode};
use crate::manifest::ID;
use crate::store;
use crate::write::{self, WritePolicy, WriteRequest};

const UI_SHELL: &str = "service.ui.shell";
const UI_CONVERSATION: &str = "service.ui.conversation";
const SETTINGS_ID: &str = "github";
const SETTINGS_SLOT: &str = "settings:github";
const COMPOSER_SLOT: &str = "composer_top";
const SIDEBAR_SLOT: &str = "sidebar_top";
const COMPOSER_SURFACE: &str = "nacho.github.approval-card";
const SIDEBAR_SURFACE: &str = "nacho.github.pending-strip";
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
    for (id, slot, priority) in [
        ("nacho.github.settings", SETTINGS_SLOT, 100),
        ("nacho.github.approvals", COMPOSER_SLOT, 100),
        ("nacho.github.sidebar", SIDEBAR_SLOT, 100),
    ] {
        let provider = json!({
            "id": id,
            "plugin_id": ID,
            "service": services::GITHUB,
            "slot": slot,
            "priority": priority,
            "scoped_invalidation": true
        });
        let _ = call_void(host, UI_SHELL, "register_slot_provider", &provider).await;
    }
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
        COMPOSER_SLOT => composer_surface(host).await,
        SIDEBAR_SLOT => sidebar_surface(host).await,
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

async fn composer_surface<H: Host>(host: &H) -> Result<Value, HostError> {
    let selected = selected_session(host).await;
    let pending = write::pending_requests(host).await?;
    let matching: Vec<WriteRequest> = pending
        .into_iter()
        .filter(|request| {
            selected.as_deref().is_some_and(|session| {
                request.session_id == session || request.root_session_id == session
            })
        })
        .collect();
    if matching.is_empty() {
        return Ok(Value::Null);
    }
    let cards: Vec<UiNode> = matching.iter().map(approval_card).collect();
    encode(&surface(COMPOSER_SURFACE, column(10, cards)))
}

async fn sidebar_surface<H: Host>(host: &H) -> Result<Value, HostError> {
    let pending = write::pending_requests(host).await?;
    if pending.is_empty() {
        return Ok(Value::Null);
    }
    let count = pending.len();
    let mut children = vec![row(
        6,
        vec![text(
            &format!("{count} GitHub write approval(s) waiting"),
            TextSize::Xs,
            UiTone::Warning,
        )],
    )];
    for request in pending.into_iter().take(3) {
        children.push(UiNode::ListItem {
            id: format!("github-pending-{}", request.id),
            icon: Some("github".to_owned()),
            title: request.summary.clone(),
            subtitle: Some(
                request
                    .thread_title
                    .clone()
                    .unwrap_or_else(|| request.root_session_id.clone()),
            ),
            trailing: Some("Review".to_owned()),
            badge: None,
            active: false,
            service: UI_SHELL.to_owned(),
            plugin_id: "nacho.ui.shell".to_owned(),
            action_id: "select_session".to_owned(),
            payload: json!({ "session_id": request.root_session_id }),
        });
    }
    let root = boxed(
        NodeStyle {
            gap: Some(6),
            padding_x: Some(8),
            padding_y: Some(8),
            radius: Some(10),
            bg: Some(SurfaceBg::WarningSoft),
            border: Some(BorderSide::All),
            ..NodeStyle::default()
        },
        children,
    );
    encode(&surface(SIDEBAR_SURFACE, root))
}

fn approval_card(request: &WriteRequest) -> UiNode {
    let mut children = vec![
        row(
            8,
            vec![
                icon("git-branch", 14, UiTone::Warning),
                bold(
                    "GitHub write approval required",
                    TextSize::Base,
                    UiTone::Default,
                ),
            ],
        ),
        bold(&request.summary, TextSize::Sm, UiTone::Default),
        text(
            &format!("{} · Account {}", request.detail, request.account),
            TextSize::Xs,
            UiTone::Muted,
        ),
        text(
            &format!(
                "Thread {}",
                request
                    .thread_title
                    .as_deref()
                    .unwrap_or(&request.root_session_id)
            ),
            TextSize::Xs,
            UiTone::Muted,
        ),
    ];
    if let Some(warning) = request.warning.as_deref() {
        children.push(text(warning, TextSize::Xs, UiTone::Danger));
    }
    let blocked = request.warning.is_some();
    children.push(UiNode::Collapsible {
        id: format!("github-details-{}", request.id),
        title: "Review details".to_owned(),
        subtitle: None,
        trailing: None,
        icon: Some("info".to_owned()),
        tone: UiTone::Default,
        default_open: false,
        live: false,
        children: vec![text(&request.detail, TextSize::Xs, UiTone::Muted)],
    });
    children.push(buttons_row(request, blocked));
    boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(8),
            padding_x: Some(12),
            padding_y: Some(10),
            radius: Some(12),
            bg: Some(SurfaceBg::Card),
            border: Some(BorderSide::All),
            ..NodeStyle::default()
        },
        children,
    )
}

fn buttons_row(request: &WriteRequest, blocked: bool) -> UiNode {
    let mut buttons = vec![button(
        &format!("github-reject-{}", request.id),
        "Reject",
        ButtonVariant::Ghost,
        "reject_write",
        &request.id,
    )];
    if blocked {
        buttons.push(button(
            &format!("github-settings-{}", request.id),
            "Open GitHub settings",
            ButtonVariant::Secondary,
            "open_settings",
            &request.id,
        ));
        return row(8, buttons);
    }
    buttons.push(button(
        &format!("github-accept-{}", request.id),
        "Accept",
        ButtonVariant::Primary,
        "approve_write",
        &request.id,
    ));
    buttons.push(button(
        &format!("github-always-{}", request.id),
        "Always accept for all threads",
        ButtonVariant::Secondary,
        "always_accept_write",
        &request.id,
    ));
    row(8, buttons)
}

fn button(id: &str, label: &str, variant: ButtonVariant, action: &str, request_id: &str) -> UiNode {
    let (service, plugin, action_id, payload) = match action {
        "open_settings" => (
            UI_CONVERSATION,
            "nacho.ui.conversation",
            "set_settings_tab",
            json!({ "tab": SETTINGS_ID }),
        ),
        "set_write_policy" => (
            services::GITHUB,
            ID,
            "set_write_policy",
            json!({ "policy": "full_access" }),
        ),
        _ => (
            services::GITHUB,
            ID,
            action,
            json!({ "request_id": request_id }),
        ),
    };
    UiNode::ActionButton {
        id: id.to_owned(),
        label: Some(label.to_owned()),
        icon: None,
        tooltip: None,
        variant,
        service: service.to_owned(),
        plugin_id: plugin.to_owned(),
        action_id: action_id.to_owned(),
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
            "Full access — all GitHub writes run without prompts.",
            "shield-off",
        ),
        WritePolicy::Ask => (
            "Ask before writing",
            "Ask before writing — writes wait for your approval.",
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

async fn selected_session<H: Host>(host: &H) -> Option<String> {
    let value = call_json::<_, _, Value>(host, UI_SHELL, "get_state", &Value::Null)
        .await
        .ok()?;
    value
        .get("selected_session_id")
        .and_then(Value::as_str)
        .map(str::to_owned)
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

fn icon(name: &str, size: u16, tone: UiTone) -> UiNode {
    UiNode::Icon {
        name: name.to_owned(),
        size: Some(size),
        tone,
        color: None,
    }
}

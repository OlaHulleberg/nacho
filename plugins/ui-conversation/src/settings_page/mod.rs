mod accounts;
mod appearance;
mod attachments;
mod compact;
mod devices;
pub(crate) mod permissions;
mod workspaces;

use nacho_contracts::accounts::ListAccountsRes;
use nacho_contracts::services;
use nacho_contracts::ui::{
    Align, Axis, BorderSide, ButtonVariant, Justify, NodeStyle, SurfaceBg, TextSize, UiActionReq,
    UiActionRes, UiClientContext, UiClientRequest, UiNode, UiTone,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::chat;
use crate::host::{Host, HostError, call_json};
use crate::manifest::{ID, SERVICE};
use crate::nodes::{self, Action};
use crate::projects::{self, ProjectsView};

use crate::state::StudioState;

const INDEX: &str = "__index";
type Section<'a> = (&'a str, &'a str, &'a str, i32);

const SECTIONS: [Section<'static>; 7] = [
    ("general", "General", "sliders-horizontal", 10),
    ("account", "Account & Devices", "user", 20),
    ("agents", "Agents & Models", "sparkles", 30),
    ("workspaces", "Workspaces", "folder", 40),
    ("permissions", "Permissions", "shield", 50),
    ("integrations", "Integrations", "plug", 60),
    ("system", "Updates & Advanced", "settings-2", 70),
];

#[derive(Debug, Clone, Deserialize)]
struct ExtraSection {
    id: String,
    label: String,
    icon: String,
    slot: String,
    #[serde(default = "default_extra_order")]
    order: i32,
    #[serde(default)]
    replaces: Vec<String>,
    #[serde(default)]
    parent: Option<String>,
}

fn default_extra_order() -> i32 {
    100
}

#[derive(Debug, Default, Deserialize)]
struct ShellExtRes {
    #[serde(default)]
    settings_sections: Vec<ExtraSection>,
}

async fn load_extra_sections<H: Host>(host: &H) -> Vec<ExtraSection> {
    call_json::<_, _, ShellExtRes>(host, "service.ui.shell", "list_extensions", &Value::Null)
        .await
        .map_or_else(|_| Vec::new(), |ext| ext.settings_sections)
        .into_iter()
        .filter(|s| normalize_settings_tab(&s.id) == s.id)
        .filter(|s| !SECTIONS.iter().any(|(id, _, _, _)| *id == s.id))
        .collect()
}

fn is_replaced(id: &str, extras: &[ExtraSection]) -> bool {
    extras
        .iter()
        .any(|extra| extra.replaces.iter().any(|r| r == id))
}

fn replacement_for<'a>(id: &str, extras: &'a [ExtraSection]) -> Option<&'a str> {
    extras
        .iter()
        .find(|extra| extra.replaces.iter().any(|r| r == id))
        .map(|extra| extra.id.as_str())
}

pub(crate) async fn resolve_tab<H: Host>(host: &H, tab: &str) -> String {
    if tab == INDEX {
        return INDEX.to_owned();
    }
    let extras = load_extra_sections(host).await;
    resolve_tab_with_extras(tab, &extras)
}

pub(crate) async fn page<H: Host>(
    host: &H,
    studio: &StudioState,
    client_context: Option<&UiClientContext>,
) -> UiNode {
    let extras = load_extra_sections(host).await;
    let compact = nodes::is_compact(client_context);
    let index = compact && studio.settings_tab == INDEX;
    let tab = if index {
        INDEX.to_owned()
    } else {
        resolve_tab_with_extras(&studio.settings_tab, &extras)
    };
    let show_navigation = !compact || index;
    let accounts = if show_navigation || tab == "account" {
        call_json(host, services::ACCOUNTS, "list", &Value::Null)
            .await
            .unwrap_or_default()
    } else {
        ListAccountsRes::default()
    };
    let projects = if show_navigation || tab == "workspaces" {
        projects::load(host, None).await
    } else {
        ProjectsView::default()
    };
    let view = NavView {
        mobile: client_context
            .is_some_and(|client| client.form_factor == nacho_contracts::ui::UiFormFactor::Mobile),
        current: &tab,
        studio,
        accounts: &accounts,
        projects: &projects,
        extras: &extras,
    };
    let children = if index {
        compact::index(&view)
    } else {
        pane_content(host, &view, client_context).await
    };
    let mut stage = if compact {
        compact::page(&tab, children)
    } else {
        wide_page(&view, children)
    };
    if let Some(pending) = accounts::load_pending(host).await {
        stage.push(accounts::confirm_modal(&pending));
    }
    nodes::stage(stage)
}

fn wide_page(view: &NavView<'_>, children: Vec<UiNode>) -> Vec<UiNode> {
    let tab = view.current;
    let split = nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        vec![settings_nav(view), scroll(tab, 24, children)],
    );
    let label = tab_label(tab, view.extras);
    vec![top_bar(&label, view.studio.sidebar_open), split]
}

fn scroll(tab: &str, padding: u16, children: Vec<UiNode>) -> UiNode {
    UiNode::Scroll {
        id: format!("settings-scroll-{tab}"),
        style: NodeStyle {
            axis: Axis::Vertical,
            flex_grow: Some(1),
            padding_x: Some(padding),
            padding_y: Some(padding),
            animation: Some(nodes::fade_in()),
            ..NodeStyle::default()
        },
        mode: nacho_contracts::ui::ScrollMode::Standard,
        on_near_start: None,
        on_near_end: None,
        children: vec![nodes::centered(660, 16, children)],
    }
}

async fn pane_content<H: Host>(
    host: &H,
    view: &NavView<'_>,
    client_context: Option<&UiClientContext>,
) -> Vec<UiNode> {
    let mut children = if let Some(extra) = view.extras.iter().find(|s| s.id == view.current) {
        let mut slot = chat::shell_slot(host, &extra.slot, client_context).await;
        if slot.is_empty() {
            slot.push(section_title(
                &extra.label,
                if nodes::is_compact(client_context) {
                    "This section is unavailable. Go back to Settings to choose another section."
                } else {
                    "This section is unavailable. Choose another Settings tab."
                },
            ));
        }
        if let Some(parent) = extra.parent.as_deref() {
            slot.insert(
                0,
                Action::new("settings-parent", "service.ui.shell", "set_view")
                    .icon("arrow-left")
                    .label(&tab_label(parent, view.extras))
                    .variant(ButtonVariant::Ghost)
                    .payload(json!({"view":"settings","tab":parent}))
                    .build(),
            );
        }
        slot
    } else {
        match view.current {
            "account" => vec![
                accounts::section(view.accounts),
                devices::section(host, client_context).await,
            ],
            "agents" => agents(host, client_context).await,
            "workspaces" => vec![workspaces::section(view.projects, view.studio, view.mobile)],
            "permissions" => vec![permissions::section(host).await],
            "integrations" => integrations(view.extras),
            "system" => system(host, view, client_context).await,
            _ => general(host, view, client_context).await,
        }
    };
    if view.current == "agents"
        && let Some(message) = view.studio.status_banner.as_deref()
    {
        children.insert(0, chat::banner(message));
    }
    children
}

async fn general(
    host: &impl Host,
    view: &NavView<'_>,
    client: Option<&UiClientContext>,
) -> Vec<UiNode> {
    let mut rows = vec![appearance::section(view.studio, client)];
    if !view.mobile {
        rows.extend(chat::shell_slot(host, "settings:voice", client).await);
    }
    rows.extend(chat::shell_slot(host, "settings:thread-titles", client).await);
    rows.push(attachments::control(view.studio));
    rows
}

async fn agents(host: &impl Host, client: Option<&UiClientContext>) -> Vec<UiNode> {
    let mut rows = chat::shell_slot(host, "settings:agents", client).await;
    if rows.is_empty() {
        rows.push(section_title(
            "Agents & Models",
            "Agent settings are unavailable.",
        ));
    }
    rows.extend(chat::shell_slot(host, "settings:agents-md", client).await);
    rows
}

fn integrations(extras: &[ExtraSection]) -> Vec<UiNode> {
    let mut children: Vec<_> = extras
        .iter()
        .filter(|e| e.parent.as_deref() == Some("integrations"))
        .collect();
    children.sort_by_key(|e| e.order);
    if children.is_empty() {
        return vec![section_title(
            "Integrations",
            "No integrations are available.",
        )];
    }
    let rows = children
        .into_iter()
        .map(|e| compact::row(&e.id, &e.label, &e.icon, None))
        .collect();
    vec![
        section_title("Integrations", "Manage connected services."),
        nodes::boxed(settings_group_style(), rows),
    ]
}

async fn system(
    host: &impl Host,
    view: &NavView<'_>,
    client: Option<&UiClientContext>,
) -> Vec<UiNode> {
    let mut rows = chat::shell_slot(host, "settings:updates", client).await;
    let mut advanced = Vec::new();
    advanced.extend(permissions::devtools_section(host, view.studio, client).await);
    advanced.extend(chat::shell_slot(host, "settings:compute-advanced", client).await);
    if !view.mobile {
        advanced.extend(chat::shell_slot(host, "settings:updates-advanced", client).await);
    }
    if !advanced.is_empty() {
        rows.push(UiNode::Collapsible {
            id: "settings-advanced".into(),
            title: "Advanced / Developer".into(),
            subtitle: None,
            trailing: None,
            icon: None,
            tone: UiTone::Default,
            default_open: false,
            live: false,
            children: advanced,
        });
    }
    if rows.is_empty() {
        rows.push(section_title(
            "Updates & Advanced",
            "No update or advanced settings are available.",
        ));
    }
    rows
}

pub(crate) async fn action<H: Host>(
    host: &H,
    request: UiActionReq,
    client_context: Option<UiClientContext>,
) -> Result<UiActionRes, HostError> {
    match request.action_id.as_str() {
        "refresh_devices"
        | "request_device_revoke"
        | "cancel_device_revoke"
        | "confirm_device_revoke" => devices::apply(host, request, client_context.as_ref()).await,
        "set_attachment_retention" => attachments::apply(host, &request.payload).await,
        "submit_workspace_repo" => workspaces::add_repo(host, &request.payload).await,
        "submit_workspace_folder" => workspaces::add(host, &request.payload).await,
        "request_workspace_removal" | "cancel_workspace_removal" | "confirm_workspace_removal" => {
            workspaces::removal::apply(host, request).await
        }
        "set_permission_grant" | "clear_remembered_approvals" | "reset_overrides" => {
            permissions::apply(host, request, client_context).await
        }
        "request_account_sign_out" | "cancel_account_sign_out" | "confirm_account_sign_out" => {
            accounts::apply(host, request, client_context).await
        }
        _ => Ok(crate::api::failed("Unknown settings action".into())),
    }
}

fn sections(extras: &[ExtraSection]) -> Vec<Section<'_>> {
    let mut entries: Vec<_> = SECTIONS
        .into_iter()
        .filter(|(id, _, _, _)| !is_replaced(id, extras))
        .collect();
    entries.extend(extras.iter().filter(|e| e.parent.is_none()).map(|extra| {
        (
            extra.id.as_str(),
            extra.label.as_str(),
            extra.icon.as_str(),
            extra.order,
        )
    }));
    entries.sort_by_key(|(id, _, _, order)| (*order, *id));
    entries
}

pub(crate) fn normalize_settings_tab(tab: &str) -> &str {
    match tab {
        "appearance" | "attachments" | "voice" | "thread-titles" => "general",
        "accounts" | "devices" => "account",
        "runtimes" | "compute" | "acp-agents" | "sandboxes" | "agents-md" => "agents",
        "updates" => "system",
        other => other,
    }
}

fn resolve_tab_with_extras(tab: &str, extras: &[ExtraSection]) -> String {
    let tab = normalize_settings_tab(tab);
    if extras.iter().any(|s| s.id == tab) {
        return tab.to_owned();
    }
    if let Some(target) = replacement_for(tab, extras) {
        return target.to_owned();
    }
    if SECTIONS
        .iter()
        .any(|(id, _, _, _)| *id == tab && !is_replaced(id, extras))
    {
        return tab.to_owned();
    }
    "general".into()
}

fn tab_label(tab: &str, extras: &[ExtraSection]) -> String {
    if let Some(extra) = extras.iter().find(|s| s.id == tab) {
        return extra.label.clone();
    }
    SECTIONS
        .iter()
        .find(|s| s.0 == tab)
        .map_or("General", |s| s.1)
        .into()
}

fn top_bar(label: &str, sidebar_open: bool) -> UiNode {
    let mut left = Vec::new();
    if !sidebar_open {
        left.push(UiNode::WindowControls);
    }
    left.push(nodes::header::detail(vec![
        nodes::text("Settings", TextSize::Sm, UiTone::Muted),
        nodes::text("/", TextSize::Sm, UiTone::Muted),
    ]));
    left.push(nodes::header::title(label));
    let back = Action::new("settings-back", "service.ui.shell", "back")
        .icon("x")
        .tooltip("Back")
        .variant(ButtonVariant::Icon)
        .build();
    nodes::header::bar(nodes::header::identity(None, left), vec![back])
}

struct NavView<'a> {
    mobile: bool,
    current: &'a str,
    studio: &'a StudioState,
    accounts: &'a ListAccountsRes,
    projects: &'a ProjectsView,
    extras: &'a [ExtraSection],
}

fn settings_nav(view: &NavView<'_>) -> UiNode {
    let mut items = vec![nodes::boxed(
        NodeStyle {
            padding_x: Some(8),
            padding_y: Some(6),
            ..NodeStyle::default()
        },
        vec![crate::art::display("Settings", 26, false, None)],
    )];
    let active = view
        .extras
        .iter()
        .find(|e| e.id == view.current)
        .and_then(|e| e.parent.as_deref())
        .unwrap_or(view.current);
    for (id, label, icon, _) in sections(view.extras) {
        items.push(settings_nav_item(
            id,
            label,
            icon,
            builtin_nav_badge(id, view),
            active == id,
        ));
    }
    let footer = NodeStyle {
        axis: Axis::Vertical,
        border: Some(BorderSide::Top),
        ..Default::default()
    };
    let list = nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            flex_grow: Some(1),
            overflow: Some(nacho_contracts::ui::OverflowMode::ScrollY),
            gap: Some(2),
            ..Default::default()
        },
        items,
    );
    let mut rail = vec![list, session_actions(footer.clone())];
    if !view.mobile
        && let Some(account) = accounts::signed_in_workspace(view.accounts)
        && let Some(button) = accounts::sign_out_button(account, "settings-footer-signout")
    {
        rail.push(nodes::boxed(
            NodeStyle {
                padding_y: Some(10),
                ..footer
            },
            vec![button],
        ));
    }
    settings_nav_panel(rail)
}

pub(super) fn session_actions(style: NodeStyle) -> UiNode {
    nodes::boxed(
        NodeStyle {
            session_actions: Some(true),
            ..style
        },
        Vec::new(),
    )
}

fn settings_nav_panel(items: Vec<UiNode>) -> UiNode {
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            key: Some("settings-navigation".into()),
            compact_pane: Some(Box::new(nacho_contracts::ui::CompactPane {
                label: "Sections".into(),
                icon: "list".into(),
                primary_selection: None,
                ..Default::default()
            })),
            width: Some(236),

            full_height: true,
            padding_x: Some(10),
            padding_y: Some(12),
            gap: Some(2),
            bg: Some(SurfaceBg::Panel),
            border: Some(BorderSide::Right),
            ..NodeStyle::default()
        },
        items,
    )
}

fn builtin_nav_badge(id: &str, view: &NavView<'_>) -> Option<String> {
    match id {
        "workspaces" => Some(view.projects.projects.len().to_string()),
        "general" => Some(if view.studio.theme_mode == "light" {
            "Day".to_owned()
        } else {
            "Night".to_owned()
        }),
        _ => None,
    }
}

fn settings_nav_item(
    id: &str,
    label: &str,
    icon: &str,
    badge: Option<String>,
    active: bool,
) -> UiNode {
    UiNode::ListItem {
        id: format!("settings-tab-{id}"),
        icon: Some(icon.to_owned()),
        title: label.to_owned(),
        subtitle: None,
        trailing: None,
        badge,
        active,
        service: "service.ui.shell".to_owned(),
        plugin_id: String::new(),
        action_id: "set_view".to_owned(),
        payload: json!({ "view": "settings", "tab": id }),
    }
}

pub(super) fn section_title(title: &str, subtitle: &str) -> UiNode {
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(4),
            ..NodeStyle::default()
        },
        vec![
            crate::art::display(title, 28, false, None),
            nodes::text(subtitle, TextSize::Xs, UiTone::Muted),
        ],
    )
}

pub(super) fn settings_group_style() -> NodeStyle {
    NodeStyle {
        axis: Axis::Vertical,
        radius: Some(10),
        bg: Some(SurfaceBg::Card),
        ..NodeStyle::default()
    }
}

pub(super) fn group_row(children: Vec<UiNode>) -> UiNode {
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(8),
            padding_x: Some(16),
            padding_y: Some(12),
            ..NodeStyle::default()
        },
        children,
    )
}

struct ToggleRowSpec<'a> {
    id: &'a str,
    title: &'a str,
    subtitle: &'a str,
    checked: bool,
    service: &'a str,
    payload: Value,
    action_id: &'a str,
}

fn toggle_setting_row(spec: ToggleRowSpec<'_>) -> UiNode {
    let copy = nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(2),
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        vec![
            nodes::bold(spec.title, TextSize::Sm, UiTone::Default),
            nodes::text(spec.subtitle, TextSize::Xs, UiTone::Muted),
        ],
    );
    let toggle = UiNode::ToggleSwitch {
        id: spec.id.to_owned(),
        label: None,
        checked: spec.checked,
        service: spec.service.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: spec.action_id.to_owned(),
        payload: spec.payload,
    };
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            justify: Some(Justify::Between),
            gap: Some(12),
            ..NodeStyle::default()
        },
        vec![copy, toggle],
    )
}

fn identity_row(icon: &str, title: &str, detail: &str, trailing: Option<UiNode>) -> UiNode {
    let copy = nodes::boxed(
        NodeStyle {
            flex_grow: Some(1),
            gap: Some(4),
            ..Default::default()
        },
        vec![
            nodes::bold(title, TextSize::Sm, UiTone::Default),
            nodes::text(detail, TextSize::Xs, UiTone::Muted),
        ],
    );
    let mut children = vec![nodes::icon(icon, 16, UiTone::Muted), copy];
    children.extend(trailing);
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            gap: Some(12),
            padding_x: Some(16),
            padding_y: Some(12),
            ..Default::default()
        },
        children,
    )
}

fn feedback(message: &str, tone: UiTone) -> UiNode {
    let icon = match tone {
        UiTone::Success => "circle-check",
        UiTone::Danger => "circle-alert",
        _ => "clock",
    };
    nodes::row(
        8,
        vec![
            nodes::icon(icon, 14, tone),
            nodes::text(message, TextSize::Xs, tone),
        ],
    )
}

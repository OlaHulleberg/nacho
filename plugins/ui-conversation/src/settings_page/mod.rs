mod accounts;
mod appearance;
mod attachments;
mod permissions;
mod runtimes;
mod workspaces;

use nacho_contracts::runtime::ListRuntimesRes;
use nacho_contracts::services;
use nacho_contracts::ui::{
    Align, Axis, BorderSide, ButtonVariant, Justify, NodeStyle, SurfaceBg, TextSize, UiActionReq,
    UiActionRes, UiClientContext, UiClientRequest, UiNode, UiTone, WindowRegion,
};
use serde::Deserialize;
use serde_json::{Value, json};

use self::runtimes::runtimes_section;
use crate::chat;
use crate::host::{Host, HostError, call_json};
use crate::manifest::{ID, SERVICE};
use crate::nodes::{self, Action};
use crate::projects::{self, ProjectsView};
use crate::runtime;
use crate::state::StudioState;

const SECTIONS: [(&str, &str, &str, i32); 6] = [
    ("runtimes", "Runtimes", "cpu", 20),
    ("accounts", "Accounts", "user", 30),
    ("workspaces", "Workspaces", "folder", 40),
    ("attachments", "Attachments", "paperclip", 45),
    ("appearance", "Appearance", "monitor", 50),
    ("permissions", "Permissions", "shield", 60),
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
    let extras = load_extra_sections(host).await;
    resolve_tab_with_extras(tab, &extras)
}

pub(crate) async fn page<H: Host>(
    host: &H,
    studio: &StudioState,
    client_context: Option<&UiClientContext>,
) -> UiNode {
    let extras = load_extra_sections(host).await;
    let tab = active_tab(studio, &extras);
    let label = tab_label(&tab, &extras);
    let runtimes = runtime::list(host).await;
    let projects = projects::load(host, None).await;
    let view = NavView {
        current: &tab,
        studio,
        runtimes: &runtimes,
        projects: &projects,
        extras: &extras,
    };
    let nav = settings_nav(&view);
    let pane_children = pane_content(host, &view, client_context).await;
    let pane = UiNode::Scroll {
        id: format!("settings-scroll-{tab}"),
        style: NodeStyle {
            axis: Axis::Vertical,
            flex_grow: Some(1),
            padding_x: Some(24),
            padding_y: Some(24),
            animation: Some(nodes::fade_in()),
            ..NodeStyle::default()
        },
        mode: nacho_contracts::ui::ScrollMode::Standard,
        on_near_start: None,
        on_near_end: None,
        children: vec![nodes::centered(660, 16, pane_children)],
    };
    let split = nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        vec![nav, pane],
    );
    nodes::stage(vec![top_bar(&label, studio.sidebar_open), split])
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
                "This section is unavailable. Choose another Settings tab.",
            ));
        }
        slot
    } else {
        vec![match view.current {
            "accounts" => accounts::section(host).await,
            "workspaces" => workspaces::section(view.projects, view.studio),
            "appearance" => appearance::section(view.studio),
            "attachments" => attachments::section(view.studio),
            "permissions" => permissions::section(host, view.studio).await,
            _ => runtimes_section(view.runtimes),
        }]
    };
    if view.studio.settings_tab == "agents"
        && let Some(message) = view.studio.status_banner.as_deref()
    {
        children.insert(0, chat::banner(message));
    }
    children
}

pub(crate) async fn action<H: Host>(
    host: &H,
    request: UiActionReq,
    client_context: Option<UiClientContext>,
) -> Result<UiActionRes, HostError> {
    match request.action_id.as_str() {
        "set_attachment_retention" => attachments::apply(host, &request.payload).await,
        "submit_workspace_folder" => workspaces::add(host, &request.payload).await,
        "request_workspace_removal" | "cancel_workspace_removal" | "confirm_workspace_removal" => {
            workspaces::removal::apply(host, request).await
        }
        "toggle_scope" | "reset_overrides" => {
            permissions::apply(host, request, client_context).await
        }
        "request_account_sign_out" | "cancel_account_sign_out" | "confirm_account_sign_out" => {
            accounts::apply(host, request, client_context).await
        }
        _ => Ok(crate::api::failed("Unknown settings action".into())),
    }
}

fn default_tab(extras: &[ExtraSection]) -> String {
    let builtin_min = SECTIONS
        .iter()
        .filter(|(id, _, _, _)| !is_replaced(id, extras))
        .map(|(id, _, _, order)| (*order, *id));
    let extra_min = extras.iter().map(|extra| (extra.order, extra.id.as_str()));
    builtin_min
        .chain(extra_min)
        .min_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1)))
        .map_or_else(|| "runtimes".to_owned(), |(_, id)| id.to_owned())
}

fn resolve_tab_with_extras(tab: &str, extras: &[ExtraSection]) -> String {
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
    default_tab(extras)
}

fn active_tab(studio: &StudioState, extras: &[ExtraSection]) -> String {
    resolve_tab_with_extras(studio.settings_tab.as_str(), extras)
}

fn tab_label(tab: &str, extras: &[ExtraSection]) -> String {
    if let Some(extra) = extras.iter().find(|s| s.id == tab) {
        return extra.label.clone();
    }
    match tab {
        "accounts" => "Accounts",
        "workspaces" => "Workspaces",
        "attachments" => "Attachments",
        "appearance" => "Appearance",
        "permissions" => "Permissions",
        _ => "Runtimes",
    }
    .to_owned()
}

fn top_bar(label: &str, sidebar_open: bool) -> UiNode {
    let mut left = Vec::new();
    if !sidebar_open {
        left.push(UiNode::WindowControls);
    }
    left.push(nodes::row(
        6,
        vec![
            nodes::text("Settings", TextSize::Sm, UiTone::Muted),
            nodes::text("/", TextSize::Sm, UiTone::Muted),
            nodes::bold(label, TextSize::Sm, UiTone::Default),
        ],
    ));
    let back = Action::new("settings-back", "service.ui.shell", "back")
        .icon("x")
        .tooltip("Back")
        .variant(ButtonVariant::Icon)
        .build();
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            height: Some(46),
            padding_x: Some(18),
            align: Some(Align::Center),
            justify: Some(Justify::Between),
            window_region: WindowRegion::Drag,
            ..NodeStyle::default()
        },
        vec![nodes::row(10, left), back],
    )
}

struct NavView<'a> {
    current: &'a str,
    studio: &'a StudioState,
    runtimes: &'a ListRuntimesRes,
    projects: &'a ProjectsView,
    extras: &'a [ExtraSection],
}

fn settings_nav(view: &NavView<'_>) -> UiNode {
    let mut entries: Vec<(i32, String, String, String, Option<String>)> = Vec::new();
    for (id, label, icon, order) in SECTIONS {
        if is_replaced(id, view.extras) {
            continue;
        }
        entries.push((
            order,
            id.to_owned(),
            label.to_owned(),
            icon.to_owned(),
            builtin_nav_badge(id, view),
        ));
    }
    for extra in view.extras {
        entries.push((
            extra.order,
            extra.id.clone(),
            extra.label.clone(),
            extra.icon.clone(),
            None,
        ));
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let mut items = vec![nodes::boxed(
        NodeStyle {
            padding_x: Some(8),
            padding_y: Some(6),
            ..NodeStyle::default()
        },
        vec![crate::art::display("Settings", 26, false, None)],
    )];
    for (_, id, label, icon, badge) in entries {
        items.push(settings_nav_item(
            &id,
            &label,
            &icon,
            badge,
            view.current == id,
        ));
    }
    settings_nav_panel(items)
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
            })),
            width: Some(200),
            overflow: Some(nacho_contracts::ui::OverflowMode::ScrollY),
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
        "runtimes" => Some(view.runtimes.runtimes.len().to_string()),
        "workspaces" => Some(view.projects.projects.len().to_string()),
        "appearance" => Some(if view.studio.theme_mode == "light" {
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

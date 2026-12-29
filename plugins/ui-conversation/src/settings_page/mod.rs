mod accounts;
mod appearance;
mod attachments;
mod compact;
mod devices;
mod permissions;
mod runtimes;
mod workspaces;

use nacho_contracts::runtime::ListRuntimesRes;
use nacho_contracts::services;
use nacho_contracts::ui::{
    Align, Axis, BorderSide, ButtonVariant, Justify, NodeStyle, SurfaceBg, TextSize, UiActionReq,
    UiActionRes, UiClientContext, UiClientRequest, UiNode, UiTone,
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

const INDEX: &str = "__index";
type Section<'a> = (&'a str, &'a str, &'a str, i32);

const SECTIONS: [Section<'static>; 7] = [
    ("runtimes", "Runtimes", "cpu", 20),
    ("accounts", "Accounts", "user", 30),
    ("devices", "Devices", "monitor-smartphone", 35),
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
    let runtimes = if index || tab == "runtimes" {
        runtime::list(host).await
    } else {
        ListRuntimesRes::default()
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
        runtimes: &runtimes,
        projects: &projects,
        extras: &extras,
    };
    if index {
        return compact::page(INDEX, compact::index(&view));
    }
    let children = pane_content(host, &view, client_context).await;
    if compact {
        return compact::page(&tab, children);
    }
    let split = nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        vec![settings_nav(&view), scroll(&tab, 24, children)],
    );
    let label = tab_label(&tab, &extras);
    nodes::stage(vec![top_bar(&label, studio.sidebar_open), split])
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
        slot
    } else {
        vec![match view.current {
            "accounts" => accounts::section(host).await,
            "devices" => devices::section(host, client_context).await,
            "workspaces" => workspaces::section(view.projects, view.studio, view.mobile),
            "appearance" => appearance::section(view.studio, client_context),
            "attachments" => attachments::section(view.studio),
            "permissions" => permissions::section(host, view.studio).await,
            _ => runtimes_section(host, view.runtimes).await,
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
        "refresh_devices" | "request_device_revoke" | "cancel_device_revoke" | "confirm_device_revoke" => {
            devices::apply(host, request, client_context.as_ref()).await
        }
        "set_attachment_retention" => attachments::apply(host, &request.payload).await,
        "submit_workspace_repo" => workspaces::add_repo(host, &request.payload).await,
        "submit_workspace_folder" => workspaces::add(host, &request.payload).await,
        "request_workspace_removal" | "cancel_workspace_removal" | "confirm_workspace_removal" => {
            workspaces::removal::apply(host, request).await
        }
        "toggle_scope" | "reset_overrides" => {
            permissions::apply(host, request, client_context).await
        }
        "request_runtime_disconnect" | "cancel_runtime_disconnect" | "confirm_runtime_disconnect" => {
            runtimes::disconnect::apply(host, request, client_context).await
        }
        "request_account_sign_out" | "cancel_account_sign_out" | "confirm_account_sign_out" => {
            accounts::apply(host, request, client_context).await
        }
        _ => Ok(crate::api::failed("Unknown settings action".into())),
    }
}

fn sections(extras: &[ExtraSection], mobile: bool) -> Vec<Section<'_>> {
    let mut entries: Vec<_> = SECTIONS
        .into_iter()
        .filter(|(id, _, _, _)| !is_replaced(id, extras) && !(mobile && *id == "devices"))
        .collect();
    entries.extend(extras.iter().map(|extra| {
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
    sections(extras, false)
        .first()
        .map_or("runtimes", |(id, _, _, _)| *id)
        .to_owned()
}

fn tab_label(tab: &str, extras: &[ExtraSection]) -> String {
    if let Some(extra) = extras.iter().find(|s| s.id == tab) {
        return extra.label.clone();
    }
    match tab {
        "accounts" => "Accounts",
        "devices" => "Devices",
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
    runtimes: &'a ListRuntimesRes,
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
    for (id, label, icon, _) in sections(view.extras, view.mobile) {
        items.push(settings_nav_item(
            id,
            label,
            icon,
            builtin_nav_badge(id, view),
            view.current == id,
        ));
    }
    items.push(session_actions(NodeStyle {
        axis: Axis::Vertical,
        border: Some(BorderSide::Top),
        ..NodeStyle::default()
    }));
    settings_nav_panel(items)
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

mod accounts;
mod providers;
mod runtimes;

use nacho_contracts::projects::ProjectInfo;
use nacho_contracts::runtime::ListRuntimesRes;
use nacho_contracts::services;
use nacho_contracts::ui::{
    Align, Axis, BorderSide, ButtonVariant, Justify, NodeStyle, SurfaceBg, TextSize, UiNode,
    UiTone, WindowRegion,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::chat;
use crate::host::{Host, call_json};
use crate::manifest::{ID, SERVICE};
use crate::nodes::{self, Action};
use crate::projects::{self, ProjectsView};
use crate::providers::ProvidersView;
use self::providers::providers_section;
use self::runtimes::runtimes_section;
use crate::runtime;
use crate::state::StudioState;
const SECTIONS: [(&str, &str, &str, i32); 6] = [
    ("models", "Model providers", "sparkles", 15),
    ("accounts", "Accounts", "user", 30),
    ("runtimes", "Runtimes", "cpu", 20),
    ("workspaces", "Workspaces", "folder", 40),
    ("appearance", "Appearance", "monitor", 50),
    ("permissions", "Permissions", "shield", 60),
];

#[derive(Debug, Clone, Deserialize)]
struct PermissionScopeItem {
    id: String,
    label: String,
    description: String,
    enabled: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct PermissionsView {
    #[serde(default)]
    scopes: Vec<PermissionScopeItem>,
}

async fn load_permissions<H: Host>(host: &H) -> Option<PermissionsView> {
    call_json::<_, _, PermissionsView>(host, services::DEVTOOLS, "get_permissions", &Value::Null)
        .await
        .ok()
}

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

pub(crate) async fn page<H: Host>(host: &H, studio: &StudioState) -> UiNode {
    let extras = load_extra_sections(host).await;
    let tab = active_tab(studio, &extras);
    let label = tab_label(&tab, &extras);
    let providers = crate::providers::load(host, &studio.selected_provider_id).await;
    let runtimes = runtime::list(host).await;
    let projects = projects::load(host, None).await;
    let perms = load_permissions(host).await;
    let view = NavView {
        current: &tab,
        studio,
        providers: &providers,
        runtimes: &runtimes,
        projects: &projects,
        extras: &extras,
    };
    let nav = settings_nav(view);
    let pane_children = pane_content(
        host,
        &NavView {
            current: &tab,
            studio,
            providers: &providers,
            runtimes: &runtimes,
            projects: &projects,
            extras: &extras,
        },
        perms.as_ref(),
    )
    .await;
    let pane = UiNode::Scroll {
        id: "settings-scroll".to_owned(),
        style: NodeStyle {
            axis: Axis::Vertical,
            flex_grow: Some(1),
            padding_x: Some(32),
            padding_y: Some(28),
            animation: Some(nodes::fade_in()),
            ..NodeStyle::default()
        },
        mode: nacho_contracts::ui::ScrollMode::Standard,
        on_near_start: None,
        on_near_end: None,
        children: vec![nodes::centered(660, 18, pane_children)],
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
    perms: Option<&PermissionsView>,
) -> Vec<UiNode> {
    let mut children = Vec::new();
    if let Some(message) = &view.studio.status_banner {
        children.push(chat::banner(message));
    }
    if let Some(extra) = view.extras.iter().find(|s| s.id == view.current) {
        let extra_nodes = chat::shell_slot(host, &extra.slot).await;
        if extra_nodes.is_empty() {
            children.push(section_title(&extra.label, "No content rendered."));
        } else {
            children.extend(extra_nodes);
        }
        return children;
    }
    children.push(match view.current {
        "runtimes" => runtimes_section(view.runtimes),
        "accounts" => accounts::section(host).await,
        "workspaces" => projects_section(view.projects),
        "appearance" => appearance_section(view.studio),
        "permissions" => permissions_section(perms),
        _ => providers_section(view.providers),
    });
    children
}

fn active_tab(studio: &StudioState, extras: &[ExtraSection]) -> String {
    let tab = studio.settings_tab.as_str();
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
    if let Some(target) = replacement_for("models", extras) {
        return target.to_owned();
    }
    "models".to_owned()
}

fn tab_label(tab: &str, extras: &[ExtraSection]) -> String {
    if let Some(extra) = extras.iter().find(|s| s.id == tab) {
        return extra.label.clone();
    }
    match tab {
        "runtimes" => "Runtimes",
        "workspaces" => "Workspaces",
        "appearance" => "Appearance",
        "permissions" => "Permissions",
        "accounts" => "Accounts",
        _ => "Model providers",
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
            border: Some(BorderSide::Bottom),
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
    providers: &'a ProvidersView,
    runtimes: &'a ListRuntimesRes,
    projects: &'a ProjectsView,
    extras: &'a [ExtraSection],
}

fn settings_nav(view: NavView<'_>) -> UiNode {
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
            builtin_nav_badge(id, &view),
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
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            width: Some(212),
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
        "models" => Some(if view.providers.state.ready { "Ready" } else { "Setup" }.to_owned()),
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
        service: SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "set_settings_tab".to_owned(),
        payload: json!({ "tab": id }),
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
            crate::art::display(title, 32, false, None),
            nodes::text(subtitle, TextSize::Xs, UiTone::Muted),
        ],
    )
}


fn projects_section(projects: &ProjectsView) -> UiNode {
    let active_id = projects.active.as_ref().map(|p| p.id.as_str());
    let mut rows = Vec::new();
    if projects.projects.is_empty() {
        rows.push(group_row(vec![nodes::text(
            "No workspaces yet — add a folder path below.",
            TextSize::Xs,
            UiTone::Muted,
        )]));
    } else {
        for (idx, project) in projects.projects.iter().enumerate() {
            if idx > 0 {
                rows.push(UiNode::Divider);
            }
            rows.push(project_row(project, active_id == Some(project.id.as_str())));
        }
    }
    rows.push(UiNode::Divider);
    rows.push(group_row(vec![add_project_row()]));
    let group = nodes::boxed(settings_group_style(), rows);
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(16),
            ..NodeStyle::default()
        },
        vec![
            section_title(
                "Local Workspaces",
                "Project folders available to local threads for file edits, search, shell commands, and Git diffs.",
            ),
            group,
        ],
    )
}

fn project_row(project: &ProjectInfo, active: bool) -> UiNode {
    let subtitle = match &project.git_branch {
        Some(branch) => format!("{} · {branch}", project.root_path),
        None => project.root_path.clone(),
    };
    let badge = if active {
        Some("Active".to_owned())
    } else {
        project.git_branch.clone()
    };
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            padding_x: Some(8),
            padding_y: Some(6),
            ..NodeStyle::default()
        },
        vec![UiNode::ListItem {
            id: format!("settings-project-{}", project.id),
            icon: Some("folder".to_owned()),
            title: project.name.clone(),
            subtitle: Some(subtitle),
            trailing: None,
            badge,
            active,
            service: SERVICE.to_owned(),
            plugin_id: ID.to_owned(),
            action_id: "set_project".to_owned(),
            payload: json!({ "project_id": &project.id }),
        }],
    )
}

fn add_project_row() -> UiNode {
    let input_wrap = nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        vec![UiNode::TextInput {
            field_id: "workspace_path".to_owned(),
            placeholder: "/path/to/project".to_owned(),
            value: String::new(),
            icon: Some("folder-plus".to_owned()),
            shortcut_hint: None,
            masked: false,
            service: SERVICE.to_owned(),
            plugin_id: ID.to_owned(),
            submit_action: Some("add_project".to_owned()),
        }],
    );
    let button = Action::new("project-add", SERVICE, "add_project")
        .icon("plus")
        .label("Add")
        .variant(ButtonVariant::Secondary)
        .fields(&["workspace_path"])
        .build();
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            gap: Some(8),
            align: Some(Align::Center),
            ..NodeStyle::default()
        },
        vec![input_wrap, button],
    )
}

pub(super) fn settings_group_style() -> NodeStyle {
    NodeStyle {
        axis: Axis::Vertical,
        radius: Some(12),
        bg: Some(SurfaceBg::Card),
        border: Some(BorderSide::All),
        ..NodeStyle::default()
    }
}

pub(super) fn group_row(children: Vec<UiNode>) -> UiNode {
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(14),
            padding_x: Some(16),
            padding_y: Some(14),
            ..NodeStyle::default()
        },
        children,
    )
}

fn appearance_section(studio: &StudioState) -> UiNode {
    let heading = section_title("Appearance", "Choose a reading theme and window style.");
    let themes = UiNode::Grid {
        columns: 2,
        gap: 14,
        children: vec![
            theme_choice(studio, "light", "Day"),
            theme_choice(studio, "dark", "Night"),
        ],
    };
    let titlebar_row = toggle_setting_row(ToggleRowSpec {
        id: "settings-system-titlebar",
        title: "System titlebar",
        subtitle: "Show native OS window decorations instead of integrated Mac-style controls.",
        checked: studio.use_system_titlebar,
        service: "service.ui.shell",
        action_id: "set_system_titlebar",
    });
    let artwork = toggle_setting_row(ToggleRowSpec {
        id: "settings-artwork",
        title: "Landscape artwork",
        subtitle: "Show a landscape above the composer in new threads.",
        checked: crate::art::enabled(studio),
        service: SERVICE,
        action_id: "set_artwork",
    });
    let card = nodes::boxed(
        settings_group_style(),
        vec![
            group_row(vec![titlebar_row]),
            UiNode::Divider,
            group_row(vec![artwork]),
        ],
    );
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(16),
            ..NodeStyle::default()
        },
        vec![heading, themes, card],
    )
}

fn theme_choice(studio: &StudioState, mode: &str, label: &str) -> UiNode {
    let active = studio.theme_mode == mode;
    let mut copy = vec![nodes::bold(label, TextSize::Base, UiTone::Default)];
    if active {
        copy.push(nodes::icon("check", 16, UiTone::Accent));
    }
    UiNode::Clickable {
        id: format!("theme-{mode}"),
        active,
        style: NodeStyle {
            bg: Some(if active {
                SurfaceBg::AccentSoft
            } else {
                SurfaceBg::Card
            }),
            ..settings_group_style()
        },
        service: "service.ui.theme".into(),
        plugin_id: String::new(),
        action_id: "set_mode".into(),
        payload: json!({"mode":mode}),
        context_menu: vec![],
        children: vec![
            crate::art::Scene::Cover(0).image(&format!("theme-preview-{mode}"), mode == "dark", 130),
            group_row(vec![nodes::justify_row(8, Justify::Between, copy)]),
        ],
    }
}

struct ToggleRowSpec<'a> {
    id: &'a str,
    title: &'a str,
    subtitle: &'a str,
    checked: bool,
    service: &'a str,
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
        payload: json!({}),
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

fn permissions_section(perms: Option<&PermissionsView>) -> UiNode {
    let heading = nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(4),
            ..NodeStyle::default()
        },
        vec![
            nodes::bold("Agent Self-Editing Permissions", TextSize::Lg, UiTone::Default),
            nodes::text(
                "Control which live UI and plugin-management capabilities Nacho can use. All scopes are enabled by default.",
                TextSize::Xs,
                UiTone::Muted,
            ),
        ],
    );
    let Some(view) = perms else {
        let empty = nodes::boxed(
            settings_group_style(),
            vec![group_row(vec![nodes::text(
                "No devtools permission provider is active. Enable the plugin-devtools plugin to grant live UI and plugin-management tools.",
                TextSize::Sm,
                UiTone::Muted,
            )])],
        );
        return nodes::boxed(
            NodeStyle {
                axis: Axis::Vertical,
                gap: Some(16),
                ..NodeStyle::default()
            },
            vec![heading, empty],
        );
    };
    let mut rows = Vec::new();
    for (idx, scope) in view.scopes.iter().enumerate() {
        if idx > 0 {
            rows.push(UiNode::Divider);
        }
        rows.push(group_row(vec![permission_scope_row(scope)]));
    }
    let scopes_card = nodes::boxed(settings_group_style(), rows);
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(16),
            ..NodeStyle::default()
        },
        vec![heading, scopes_card, permissions_recovery_card()],
    )
}

fn permissions_recovery_card() -> UiNode {
    let reset = Action::new(
        "devtools-reset-overrides",
        services::DEVTOOLS,
        "reset_overrides",
    )
    .icon("rotate-ccw")
    .label("Reset live UI overrides")
    .variant(ButtonVariant::Secondary)
    .build();
    nodes::boxed(
        settings_group_style(),
        vec![group_row(vec![nodes::justify_row(
            12,
            Justify::Between,
            vec![
                nodes::boxed(
                    NodeStyle {
                        axis: Axis::Vertical,
                        gap: Some(2),
                        flex_grow: Some(1),
                        ..NodeStyle::default()
                    },
                    vec![
                        nodes::bold("Live UI Recovery", TextSize::Sm, UiTone::Default),
                        nodes::text(
                            "Clear theme patches, layout patches, and live surfaces applied by Nacho.",
                            TextSize::Xs,
                            UiTone::Muted,
                        ),
                    ],
                ),
                reset,
            ],
        )])],
    )
}

fn permission_scope_row(scope: &PermissionScopeItem) -> UiNode {
    let copy = nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(2),
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        vec![
            nodes::bold(&scope.label, TextSize::Sm, UiTone::Default),
            nodes::text(&scope.description, TextSize::Xs, UiTone::Muted),
        ],
    );
    let toggle = UiNode::ToggleSwitch {
        id: format!("devtools-scope-{}", scope.id),
        label: None,
        checked: scope.enabled,
        service: services::DEVTOOLS.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "toggle_scope".to_owned(),
        payload: json!({ "scope": scope.id }),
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

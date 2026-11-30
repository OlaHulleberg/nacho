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
const SECTIONS: [(&str, &str, &str); 5] = [
    ("models", "Models", "sparkles"),
    ("runtimes", "Runtimes", "cpu"),
    ("workspaces", "Workspaces", "folder"),
    ("appearance", "Appearance", "monitor"),
    ("permissions", "Permissions", "shield"),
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

pub(crate) async fn page<H: Host>(host: &H, studio: &StudioState) -> UiNode {
    let tab = active_tab(studio);
    let providers = crate::providers::load(host, &studio.selected_provider_id).await;
    let runtimes = runtime::list(host).await;
    let projects = projects::load(host).await;
    let perms = load_permissions(host).await;
    let nav = settings_nav(tab, studio, &providers, &runtimes, &projects);
    let mut pane_children = Vec::new();
    if let Some(message) = &studio.status_banner {
        pane_children.push(chat::banner(message));
    }
    pane_children.push(match tab {
        "runtimes" => runtimes_section(&runtimes),
        "workspaces" => projects_section(&projects),
        "appearance" => appearance_section(studio),
        "permissions" => permissions_section(perms.as_ref()),
        _ => providers_section(&providers),
    });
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
    nodes::stage(vec![top_bar(tab, studio.sidebar_open), split])
}

fn active_tab(studio: &StudioState) -> &str {
    match studio.settings_tab.as_str() {
        "runtimes" => "runtimes",
        "workspaces" => "workspaces",
        "appearance" => "appearance",
        "permissions" => "permissions",
        _ => "models",
    }
}

fn tab_label(tab: &str) -> &'static str {
    match tab {
        "runtimes" => "Runtimes",
        "workspaces" => "Workspaces",
        "appearance" => "Appearance",
        "permissions" => "Permissions",
        _ => "Models",
    }
}

fn top_bar(tab: &str, sidebar_open: bool) -> UiNode {
    let mut left = Vec::new();
    if !sidebar_open {
        left.push(UiNode::WindowControls);
    }
    left.push(nodes::row(
        6,
        vec![
            nodes::text("Settings", TextSize::Sm, UiTone::Muted),
            nodes::text("/", TextSize::Sm, UiTone::Muted),
            nodes::bold(tab_label(tab), TextSize::Sm, UiTone::Default),
        ],
    ));
    let back = Action::new("settings-back", "service.ui.shell", "set_view")
        .icon("x")
        .tooltip("Back to conversation")
        .variant(ButtonVariant::Icon)
        .payload(json!({ "view": "chat" }))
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

fn settings_nav(
    current: &str,
    studio: &StudioState,
    providers: &ProvidersView,
    runtimes: &ListRuntimesRes,
    projects: &ProjectsView,
) -> UiNode {
    let mut items = vec![nodes::boxed(
        NodeStyle {
            padding_x: Some(8),
            padding_y: Some(6),
            ..NodeStyle::default()
        },
        vec![nodes::text("Configuration", TextSize::Xs, UiTone::Muted)],
    )];
    for (id, label, icon) in SECTIONS {
        let badge = match id {
            "models" => Some(if providers.state.ready { "Ready" } else { "Setup" }.to_owned()),
            "runtimes" => Some(if runtimes.default_runtime_id == "local" {
                "Local".to_owned()
            } else {
                "Cloud".to_owned()
            }),
            "workspaces" => Some(projects.projects.len().to_string()),
            "appearance" => Some(if studio.theme_mode == "light" {
                "Light".to_owned()
            } else {
                "Dark".to_owned()
            }),
            _ => None,
        };
        items.push(UiNode::ListItem {
            id: format!("settings-tab-{id}"),
            icon: Some(icon.to_owned()),
            title: label.to_owned(),
            subtitle: None,
            trailing: None,
            badge,
            active: current == id,
            service: SERVICE.to_owned(),
            plugin_id: ID.to_owned(),
            action_id: "set_settings_tab".to_owned(),
            payload: json!({ "tab": id }),
        });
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

pub(super) fn section_title(title: &str, subtitle: &str) -> UiNode {
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(4),
            ..NodeStyle::default()
        },
        vec![
            nodes::bold(title, TextSize::Lg, UiTone::Default),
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
    let heading = nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(4),
            ..NodeStyle::default()
        },
        vec![
            nodes::bold("Appearance & Window", TextSize::Lg, UiTone::Default),
            nodes::text(
                "Customize window decorations and theme mode.",
                TextSize::Xs,
                UiTone::Muted,
            ),
        ],
    );
    let titlebar_row = toggle_setting_row(ToggleRowSpec {
        id: "settings-system-titlebar",
        title: "System titlebar",
        subtitle: "Show native OS window decorations instead of integrated Mac-style controls.",
        checked: studio.use_system_titlebar,
        service: "service.ui.shell",
        action_id: "set_system_titlebar",
    });
    let dark_mode_row = toggle_setting_row(ToggleRowSpec {
        id: "settings-dark-mode",
        title: "Dark mode",
        subtitle: "Use OLED dark canvas or crisp light appearance.",
        checked: studio.theme_mode != "light",
        service: "service.ui.theme",
        action_id: "toggle_mode",
    });
    let card = nodes::boxed(
        settings_group_style(),
        vec![
            group_row(vec![titlebar_row]),
            UiNode::Divider,
            group_row(vec![dark_mode_row]),
        ],
    );
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(16),
            ..NodeStyle::default()
        },
        vec![heading, card],
    )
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

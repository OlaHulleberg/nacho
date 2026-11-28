use nacho_contracts::projects::ProjectInfo;
use nacho_contracts::providers::{KeySource, ProviderPreset};
use nacho_contracts::runtime::{
    CloudOnboardingState, ListRuntimesRes, RuntimeReadiness, RuntimeTarget,
};
use nacho_contracts::ui::{
    Align, Axis, BorderSide, ButtonVariant, DropdownItem, Justify, MenuDivider, NodeStyle,
    SurfaceBg, TextSize, UiNode, UiTone, WindowRegion,
};
use serde_json::json;

use crate::chat;
use crate::host::Host;
use crate::manifest::{ID, SERVICE};
use crate::nodes::{self, Action, Dropdown};
use crate::projects::{self, ProjectsView};
use crate::providers::{self, ProvidersView};
use crate::runtime;
use crate::state::StudioState;

const CLOUD_SERVICE: &str = "service.runtime.cloudflare";
const CLOUD_PLUGIN: &str = "nacho.runtime.cloudflare";
const SECTIONS: [(&str, &str, &str); 4] = [
    ("models", "Models", "sparkles"),
    ("runtimes", "Runtimes", "cpu"),
    ("workspaces", "Workspaces", "folder"),
    ("appearance", "Appearance", "monitor"),
];

pub(crate) async fn page<H: Host>(host: &H, studio: &StudioState) -> UiNode {
    let tab = active_tab(studio);
    let providers = providers::load_synced(host, &studio.selected_provider_id).await;
    let runtimes = runtime::list(host).await;
    let projects = projects::load(host).await;
    let nav = settings_nav(tab, studio, &providers, &runtimes, &projects);
    let mut pane_children = Vec::new();
    if let Some(message) = &studio.status_banner {
        pane_children.push(chat::banner(message));
    }
    pane_children.push(match tab {
        "runtimes" => runtimes_section(&runtimes),
        "workspaces" => projects_section(&projects),
        "appearance" => appearance_section(studio),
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
        _ => "models",
    }
}

fn tab_label(tab: &str) -> &'static str {
    match tab {
        "runtimes" => "Runtimes",
        "workspaces" => "Workspaces",
        "appearance" => "Appearance",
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

fn section_title(title: &str, subtitle: &str) -> UiNode {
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

fn providers_section(view: &ProvidersView) -> UiNode {
    let mut children = vec![
        section_title(
            "Models & Providers",
            "Connect an API key or local Ollama endpoint and pick your default coding model.",
        ),
        active_model_group(view),
        providers_grid(view),
    ];
    if let Some(provider) = &view.selected {
        children.push(config_group(view, provider));
    }
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(16),
            ..NodeStyle::default()
        },
        children,
    )
}

fn active_model_group(view: &ProvidersView) -> UiNode {
    let active_label = view
        .state
        .providers
        .iter()
        .find(|p| p.id == view.state.active_provider_id)
        .map_or(view.state.active_provider_id.as_str(), |p| p.label.as_str());
    let (tone, text, status) = if view.state.ready && !view.state.active_model.is_empty() {
        (
            UiTone::Success,
            format!("Active model · {active_label} / {}", view.state.active_model),
            nodes::badge("Connected", UiTone::Success),
        )
    } else {
        (
            UiTone::Warning,
            "Active model · None configured yet".to_owned(),
            nodes::badge("Setup required", UiTone::Warning),
        )
    };
    let left = nodes::row(
        8,
        vec![
            UiNode::StatusDot {
                tone,
                size: Some(6),
            },
            nodes::text(text, TextSize::Sm, UiTone::Default),
        ],
    );
    nodes::boxed(
        settings_group_style(),
        vec![nodes::boxed(
            NodeStyle {
                axis: Axis::Horizontal,
                align: Some(Align::Center),
                justify: Some(Justify::Between),
                padding_x: Some(16),
                padding_y: Some(12),
                gap: Some(10),
                ..NodeStyle::default()
            },
            vec![left, status],
        )],
    )
}

fn providers_grid(view: &ProvidersView) -> UiNode {
    if view.state.providers.is_empty() {
        return UiNode::Card {
            title: Some("No provider plugins".to_owned()),
            tone: UiTone::Warning,
            children: vec![nodes::text(
                "Enable or load a model provider plugin from Plugins to get started.",
                TextSize::Sm,
                UiTone::Muted,
            )],
        };
    }
    let grid = UiNode::Grid {
        columns: 3,
        gap: 4,
        children: view
            .state
            .providers
            .iter()
            .map(|provider| provider_tile(view, provider))
            .collect(),
    };
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            padding_x: Some(6),
            padding_y: Some(6),
            radius: Some(12),
            bg: Some(SurfaceBg::Panel),
            border: Some(BorderSide::All),
            ..NodeStyle::default()
        },
        vec![grid],
    )
}

fn provider_tile(view: &ProvidersView, provider: &ProviderPreset) -> UiNode {
    let selected = view
        .selected
        .as_ref()
        .is_some_and(|current| current.id == provider.id);
    let is_active = view.state.active_provider_id == provider.id && providers::ready(provider);
    let badge = if is_active {
        Some("Active".to_owned())
    } else if providers::ready(provider) {
        Some("Ready".to_owned())
    } else {
        None
    };
    UiNode::ListItem {
        id: format!("provider-{}", provider.id),
        icon: provider.icon.clone(),
        title: provider.label.clone(),
        subtitle: None,
        trailing: None,
        badge,
        active: selected,
        service: SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "set_provider".to_owned(),
        payload: json!({ "provider_id": &provider.id }),
    }
}

fn config_group(view: &ProvidersView, provider: &ProviderPreset) -> UiNode {
    let mut rows = vec![group_row(vec![config_header(view, provider)]), UiNode::Divider];
    let mut fields = Vec::new();
    if provider.requires_key {
        fields.push(key_field(provider));
    }
    fields.push(model_field(view, provider));
    fields.push(UiNode::Collapsible {
        id: format!("provider-advanced-{}", provider.id),
        title: "Advanced · Custom Base URL".to_owned(),
        subtitle: None,
        trailing: None,
        icon: Some("link".to_owned()),
        tone: UiTone::Muted,
        default_open: provider.base_url_override.is_some(),
        children: vec![base_url_field(provider)],
    });
    rows.push(group_row(fields));
    rows.push(UiNode::Divider);
    rows.push(group_row(vec![action_row(provider)]));
    let mut style = settings_group_style();
    style.animation = Some(nodes::slide_up());
    nodes::boxed(style, rows)
}

fn config_header(view: &ProvidersView, provider: &ProviderPreset) -> UiNode {
    let ready = providers::ready(provider);
    let active = view.state.active_provider_id == provider.id && ready;
    let mut left = vec![UiNode::StatusDot {
        tone: if ready {
            UiTone::Success
        } else {
            UiTone::Muted
        },
        size: Some(6),
    }];
    if let Some(icon) = provider.icon.as_deref() {
        left.push(nodes::icon(icon, 15, UiTone::Default));
    }
    left.push(nodes::bold(
        provider.label.as_str(),
        TextSize::Base,
        UiTone::Default,
    ));
    if active {
        left.push(nodes::badge("Active", UiTone::Accent));
    }
    let refresh = Action::new("provider-refresh-models", SERVICE, "refresh_models")
        .icon("refresh-cw")
        .label(&format!("{} models", provider.models.len()))
        .variant(ButtonVariant::Ghost)
        .payload(json!({ "provider_id": &provider.id }))
        .build();
    nodes::justify_row(8, Justify::Between, vec![nodes::row(8, left), refresh])
}

fn field_group(label: &str, hint: Option<String>, control: UiNode) -> UiNode {
    let mut top = vec![nodes::bold(label, TextSize::Xs, UiTone::Default)];
    if let Some(text) = hint {
        top.push(nodes::text(text, TextSize::Xs, UiTone::Muted));
    }
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(6),
            ..NodeStyle::default()
        },
        vec![nodes::justify_row(8, Justify::Between, top), control],
    )
}

fn model_field(view: &ProvidersView, provider: &ProviderPreset) -> UiNode {
    let active_model = if view.state.active_provider_id == provider.id {
        view.state.active_model.as_str()
    } else {
        ""
    };
    let current = if active_model.is_empty() {
        provider
            .models
            .first()
            .map_or("Select a model", String::as_str)
    } else {
        active_model
    };
    let items = provider
        .models
        .iter()
        .map(|model| model_item(provider, model, active_model))
        .collect();
    let picker = Dropdown::new("settings-model-dd", current)
        .variant(ButtonVariant::Secondary)
        .items(items)
        .build();
    field_group(
        "Model",
        Some("Selecting a model activates it immediately".to_owned()),
        picker,
    )
}

fn model_item(provider: &ProviderPreset, model: &str, active_model: &str) -> DropdownItem {
    let (label, vendor) = providers::split_model_display(model);
    DropdownItem {
        id: format!("settings-model-{}-{model}", provider.id),
        label: label.to_owned(),
        subtitle: None,
        icon: provider.icon.clone(),
        badge: vendor.map(str::to_owned),
        group: Some(provider.label.clone()),
        group_icon: provider.icon.clone(),
        divider: MenuDivider::None,
        active: model == active_model,
        disabled: false,
        tone: UiTone::Default,
        service: SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "set_model".to_owned(),
        payload: json!({ "provider_id": &provider.id, "model": model }),
    }
}

fn key_field(provider: &ProviderPreset) -> UiNode {
    let hint = provider
        .masked_key
        .as_deref()
        .map(|masked| format!("Saved · {masked}"));
    let input = UiNode::TextInput {
        field_id: format!("provider_api_key_{}", provider.id),
        placeholder: if provider.masked_key.is_some() {
            "Enter new key to replace saved key...".to_owned()
        } else {
            "Paste API key...".to_owned()
        },
        value: String::new(),
        icon: Some("key-round".to_owned()),
        shortcut_hint: None,
        masked: true,
        service: SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        submit_action: None,
    };
    field_group("API Key", hint, input)
}

fn base_url_field(provider: &ProviderPreset) -> UiNode {
    let input = UiNode::TextInput {
        field_id: format!("provider_base_url_{}", provider.id),
        placeholder: provider.default_base_url.clone(),
        value: provider.base_url_override.clone().unwrap_or_default(),
        icon: Some("link".to_owned()),
        shortcut_hint: None,
        masked: false,
        service: SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        submit_action: None,
    };
    field_group("Base URL", Some("Optional".to_owned()), input)
}

fn action_row(provider: &ProviderPreset) -> UiNode {
    let key_field = format!("provider_api_key_{}", provider.id);
    let url_field = format!("provider_base_url_{}", provider.id);
    let save = Action::new("provider-save", SERVICE, "save_provider")
        .icon("check")
        .label("Save & Activate")
        .variant(ButtonVariant::Primary)
        .payload(json!({ "provider_id": &provider.id }))
        .fields(&[&key_field, &url_field])
        .build();
    let test = Action::new("provider-test", SERVICE, "test_provider")
        .icon("zap")
        .label("Test")
        .variant(ButtonVariant::Secondary)
        .payload(json!({ "provider_id": &provider.id }))
        .build();
    let left = nodes::row(8, vec![save, test]);
    let mut row_items = vec![left];
    if provider.key_source == KeySource::Stored {
        row_items.push(
            Action::new("provider-clear", SERVICE, "clear_provider_key")
                .icon("trash-2")
                .label("Clear key")
                .variant(ButtonVariant::Danger)
                .payload(json!({ "provider_id": &provider.id }))
                .build(),
        );
    }
    nodes::justify_row(8, Justify::Between, row_items)
}

fn runtimes_section(list: &ListRuntimesRes) -> UiNode {
    let mut ordered: Vec<&RuntimeTarget> = list.runtimes.iter().collect();
    ordered.sort_by_key(|target| if target.id == "local" { 0 } else { 1 });
    let mut rows = Vec::new();
    for (idx, target) in ordered.into_iter().enumerate() {
        if idx > 0 {
            rows.push(UiNode::Divider);
        }
        rows.push(runtime_row(
            target,
            list.default_runtime_id.as_str(),
            &list.onboarding,
        ));
    }
    let group = nodes::boxed(settings_group_style(), rows);
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(16),
            ..NodeStyle::default()
        },
        vec![
            section_title(
                "Execution Runtimes",
                "Choose where new threads execute by default. You can also switch per-thread below the composer.",
            ),
            group,
        ],
    )
}

fn runtime_row(
    target: &RuntimeTarget,
    default_id: &str,
    onboarding: &CloudOnboardingState,
) -> UiNode {
    let detail = runtime_description(target, onboarding);
    let mut title_items = vec![
        UiNode::StatusDot {
            tone: runtime_tone(target, onboarding),
            size: Some(6),
        },
        nodes::icon(runtime::icon(target), 14, UiTone::Muted),
        nodes::bold(target.label.as_str(), TextSize::Sm, UiTone::Default),
    ];
    if target.id == "local" {
        title_items.push(nodes::badge("Recommended", UiTone::Muted));
    }
    let info = nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(4),
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        vec![
            nodes::row(6, title_items),
            nodes::text(detail, TextSize::Xs, UiTone::Muted),
        ],
    );
    let action = runtime_action(target, default_id, onboarding);
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            gap: Some(12),
            padding_x: Some(16),
            padding_y: Some(14),
            ..NodeStyle::default()
        },
        vec![info, action],
    )
}

fn runtime_description(target: &RuntimeTarget, onboarding: &CloudOnboardingState) -> String {
    if target.id == "local" {
        return "Direct access to local project files, shell commands, Git diffs, and live token streaming.".to_owned();
    }
    if target.id == "cloudflare" {
        return match onboarding {
            CloudOnboardingState::Connected { account } if !account.is_empty() => format!(
                "Connected ({account}). Remote durable threads on Cloudflare Workers with isolated code execution."
            ),
            _ => "Remote durable threads on Cloudflare Workers with isolated code execution across devices.".to_owned(),
        };
    }
    target.description.clone()
}

fn runtime_tone(target: &RuntimeTarget, onboarding: &CloudOnboardingState) -> UiTone {
    if target.readiness == RuntimeReadiness::Ready
        && !matches!(onboarding, CloudOnboardingState::Error { .. })
    {
        UiTone::Success
    } else {
        UiTone::Warning
    }
}

fn runtime_action(
    target: &RuntimeTarget,
    default_id: &str,
    onboarding: &CloudOnboardingState,
) -> UiNode {
    if target.id == "cloudflare" && target.readiness != RuntimeReadiness::Ready {
        return Action::new("runtime-sign-in", CLOUD_SERVICE, "sign_in")
            .plugin_id(CLOUD_PLUGIN)
            .icon("cloud")
            .label("Sign in")
            .variant(ButtonVariant::Primary)
            .build();
    }
    let primary = if target.id == default_id {
        nodes::badge("Default", UiTone::Accent)
    } else {
        Action::new(
            &format!("runtime-default-{}", target.id),
            SERVICE,
            "set_default_runtime",
        )
        .label("Use as default")
        .variant(ButtonVariant::Secondary)
        .payload(json!({ "runtime_id": &target.id }))
        .build()
    };
    if target.id == "cloudflare"
        && matches!(onboarding, CloudOnboardingState::Connected { .. })
    {
        let sign_out = Action::new("runtime-sign-out", CLOUD_SERVICE, "sign_out")
            .plugin_id(CLOUD_PLUGIN)
            .icon("log-out")
            .label("Sign out")
            .variant(ButtonVariant::Danger)
            .build();
        return nodes::row(8, vec![primary, sign_out]);
    }
    primary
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

fn settings_group_style() -> NodeStyle {
    NodeStyle {
        axis: Axis::Vertical,
        radius: Some(12),
        bg: Some(SurfaceBg::Card),
        border: Some(BorderSide::All),
        ..NodeStyle::default()
    }
}

fn group_row(children: Vec<UiNode>) -> UiNode {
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

use nacho_contracts::projects::ProjectInfo;
use nacho_contracts::providers::{KeySource, ProviderPreset};
use nacho_contracts::runtime::{
    CloudOnboardingState, ListRuntimesRes, RuntimeReadiness, RuntimeTarget,
};
use nacho_contracts::ui::{
    Align, Axis, BorderSide, ButtonVariant, DropdownItem, Justify, NodeStyle, SurfaceBg, TextSize,
    UiNode, UiTone,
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
const TABS: [(&str, &str, &str); 3] = [
    ("models", "Models", "sparkles"),
    ("runtimes", "Runtimes", "cpu"),
    ("workspaces", "Workspaces", "folder"),
];

pub(crate) async fn page<H: Host>(host: &H, studio: &StudioState) -> UiNode {
    let tab = active_tab(studio);
    let mut children = Vec::new();
    if let Some(message) = &studio.status_banner {
        children.push(chat::banner(message));
    }
    children.push(header(studio));
    children.push(tab_strip(tab));
    match tab {
        "runtimes" => {
            let runtimes = runtime::list(host).await;
            children.push(runtimes_section(&runtimes));
        }
        "workspaces" => {
            let projects = projects::load(host).await;
            children.push(projects_section(&projects));
        }
        _ => {
            let providers = providers::load_synced(host, &studio.selected_provider_id).await;
            children.push(providers_section(&providers));
        }
    }
    let inner = nodes::centered(680, 18, children);
    UiNode::Scroll {
        id: "settings-scroll".to_owned(),
        style: NodeStyle {
            axis: Axis::Vertical,
            flex_grow: Some(1),
            padding_x: Some(28),
            padding_y: Some(28),
            animation: Some(nodes::fade_in()),
            ..NodeStyle::default()
        },
        children: vec![inner],
    }
}

fn active_tab(studio: &StudioState) -> &str {
    match studio.settings_tab.as_str() {
        "runtimes" => "runtimes",
        "workspaces" => "workspaces",
        _ => "models",
    }
}

fn header(studio: &StudioState) -> UiNode {
    let mut title_row = Vec::new();
    if let Some(toggle) = nodes::rail_toggle(studio) {
        title_row.push(toggle);
    }
    title_row.push(nodes::bold("Settings", TextSize::Xl, UiTone::Default));
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(4),
            ..NodeStyle::default()
        },
        vec![
            nodes::row(10, title_row),
            nodes::text(
                "Configure models, execution runtimes, and local project folders.",
                TextSize::Xs,
                UiTone::Muted,
            ),
        ],
    )
}

fn tab_strip(current: &str) -> UiNode {
    let buttons = TABS
        .iter()
        .map(|(id, label, icon)| {
            Action::new(&format!("settings-tab-{id}"), SERVICE, "set_settings_tab")
                .icon(icon)
                .label(label)
                .variant(if current == *id {
                    ButtonVariant::Secondary
                } else {
                    ButtonVariant::Ghost
                })
                .payload(json!({ "tab": id }))
                .build()
        })
        .collect();
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            gap: Some(4),
            padding_x: Some(4),
            padding_y: Some(4),
            radius: Some(10),
            bg: Some(SurfaceBg::Panel),
            border: Some(BorderSide::All),
            ..NodeStyle::default()
        },
        buttons,
    )
}

fn section_title(title: &str, subtitle: &str) -> UiNode {
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(2),
            ..NodeStyle::default()
        },
        vec![
            nodes::bold(title, TextSize::Sm, UiTone::Default),
            nodes::text(subtitle, TextSize::Xs, UiTone::Muted),
        ],
    )
}

fn providers_section(view: &ProvidersView) -> UiNode {
    let mut children = vec![active_model_strip(view), providers_grid(view)];
    if let Some(provider) = &view.selected {
        children.push(config_card(view, provider));
    }
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(14),
            ..NodeStyle::default()
        },
        children,
    )
}

fn active_model_strip(view: &ProvidersView) -> UiNode {
    let active_label = view
        .state
        .providers
        .iter()
        .find(|p| p.id == view.state.active_provider_id)
        .map_or(view.state.active_provider_id.as_str(), |p| p.label.as_str());
    let (tone, text) = if view.state.ready && !view.state.active_model.is_empty() {
        (
            UiTone::Success,
            format!("Active model · {active_label} / {}", view.state.active_model),
        )
    } else {
        (
            UiTone::Warning,
            "No active model yet — add an API key below or select Ollama.".to_owned(),
        )
    };
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            gap: Some(8),
            padding_x: Some(14),
            padding_y: Some(10),
            radius: Some(10),
            bg: Some(SurfaceBg::Panel),
            border: Some(BorderSide::All),
            ..NodeStyle::default()
        },
        vec![
            UiNode::StatusDot {
                tone,
                size: Some(7),
            },
            nodes::text(text, TextSize::Xs, UiTone::Default),
        ],
    )
}

fn providers_grid(view: &ProvidersView) -> UiNode {
    if view.state.providers.is_empty() {
        return UiNode::Card {
            title: Some("No provider plugins".to_owned()),
            tone: UiTone::Warning,
            children: vec![nodes::text(
                "Install a model provider from the Marketplace to get started.",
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
            padding_x: Some(5),
            padding_y: Some(5),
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
        icon: None,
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

fn config_card(view: &ProvidersView, provider: &ProviderPreset) -> UiNode {
    let mut children = vec![config_header(view, provider)];
    if provider.requires_key {
        children.push(key_field(provider));
    }
    children.push(model_field(view, provider));
    children.push(UiNode::Collapsible {
        id: format!("provider-advanced-{}", provider.id),
        title: "Advanced · Custom Base URL".to_owned(),
        subtitle: None,
        trailing: None,
        icon: Some("link".to_owned()),
        tone: UiTone::Muted,
        default_open: provider.base_url_override.is_some(),
        children: vec![base_url_field(provider)],
    });
    children.push(action_row(provider));
    let mut style = card_style(14, 22, 20);
    style.gap = Some(16);
    style.animation = Some(nodes::slide_up());
    nodes::boxed(style, children)
}

fn config_header(view: &ProvidersView, provider: &ProviderPreset) -> UiNode {
    let active = view.state.active_provider_id == provider.id;
    let ready = providers::ready(provider);
    let mut left = vec![
        UiNode::StatusDot {
            tone: if ready {
                UiTone::Success
            } else {
                UiTone::Muted
            },
            size: Some(7),
        },
        nodes::bold(provider.label.as_str(), TextSize::Base, UiTone::Default),
    ];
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
    let mut top = vec![nodes::bold(label, TextSize::Xs, UiTone::Muted)];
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
        icon: None,
        badge: vendor.map(str::to_owned),
        active: model == active_model,
        disabled: false,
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
                .label("Clear key")
                .variant(ButtonVariant::Ghost)
                .payload(json!({ "provider_id": &provider.id }))
                .build(),
        );
    }
    nodes::justify_row(8, Justify::Between, row_items)
}

fn runtimes_section(list: &ListRuntimesRes) -> UiNode {
    let mut children = vec![section_title(
        "Execution Runtimes",
        "Choose where new threads execute by default. You can also switch per-thread in the composer.",
    )];
    let mut ordered: Vec<&RuntimeTarget> = list.runtimes.iter().collect();
    ordered.sort_by_key(|target| if target.id == "local" { 0 } else { 1 });
    children.extend(ordered.into_iter().map(|target| {
        runtime_row(target, list.default_runtime_id.as_str(), &list.onboarding)
    }));
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(12),
            ..NodeStyle::default()
        },
        children,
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
            size: Some(7),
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
    let action = runtime_action(target, default_id);
    nodes::boxed(row_style(16, 14), vec![info, action])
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

fn runtime_action(target: &RuntimeTarget, default_id: &str) -> UiNode {
    if target.id == "cloudflare" && target.readiness != RuntimeReadiness::Ready {
        return Action::new("runtime-sign-in", CLOUD_SERVICE, "sign_in")
            .plugin_id(CLOUD_PLUGIN)
            .icon("cloud")
            .label("Sign in")
            .variant(ButtonVariant::Primary)
            .build();
    }
    if target.id == default_id {
        return nodes::badge("Default", UiTone::Accent);
    }
    Action::new(
        &format!("runtime-default-{}", target.id),
        SERVICE,
        "set_default_runtime",
    )
    .label("Use as default")
    .variant(ButtonVariant::Secondary)
    .payload(json!({ "runtime_id": &target.id }))
    .build()
}

fn projects_section(projects: &ProjectsView) -> UiNode {
    let mut children = vec![section_title(
        "Local Workspaces",
        "Project folders available to local threads for file edits, search, shell commands, and Git diffs.",
    )];
    if projects.projects.is_empty() {
        children.push(nodes::text(
            "No workspaces yet — add a folder path below.",
            TextSize::Xs,
            UiTone::Muted,
        ));
    }
    let active_id = projects.active.as_ref().map(|p| p.id.as_str());
    children.extend(
        projects
            .projects
            .iter()
            .map(|project| project_row(project, active_id == Some(project.id.as_str()))),
    );
    children.push(add_project_row());
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(10),
            ..NodeStyle::default()
        },
        children,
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
            padding_x: Some(4),
            padding_y: Some(4),
            radius: Some(12),
            bg: Some(SurfaceBg::Card),
            border: Some(BorderSide::All),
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

fn row_style(padding_x: u16, padding_y: u16) -> NodeStyle {
    NodeStyle {
        axis: Axis::Horizontal,
        align: Some(Align::Center),
        gap: Some(12),
        padding_x: Some(padding_x),
        padding_y: Some(padding_y),
        radius: Some(12),
        bg: Some(SurfaceBg::Card),
        border: Some(BorderSide::All),
        ..NodeStyle::default()
    }
}

fn card_style(radius: u16, padding_x: u16, padding_y: u16) -> NodeStyle {
    NodeStyle {
        axis: Axis::Vertical,
        radius: Some(radius),
        padding_x: Some(padding_x),
        padding_y: Some(padding_y),
        gap: Some(10),
        bg: Some(SurfaceBg::Card),
        border: Some(BorderSide::All),
        ..NodeStyle::default()
    }
}

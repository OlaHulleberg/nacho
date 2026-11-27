use nacho_contracts::providers::KeySource;
use nacho_contracts::runtime::{CloudOnboardingState, ListRuntimesRes, RuntimeReadiness, RuntimeTarget};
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

pub(crate) async fn page<H: Host>(host: &H, studio: &StudioState) -> UiNode {
    let providers = providers::load(host, &studio.selected_provider_id).await;
    let runtimes = runtime::list(host).await;
    let projects = projects::load(host).await;
    let mut children = Vec::new();
    if let Some(message) = &studio.status_banner {
        children.push(chat::banner(message));
    }
    children.extend(vec![
        header(),
        section_title("Model Providers", "One plugin per provider — all live"),
        providers_grid(&providers),
        config_card(&providers),
        runtimes_section(&runtimes),
        projects_section(&projects),
    ]);
    let inner = nodes::centered(920, 18, children);
    UiNode::Scroll {
        id: "settings-scroll".to_owned(),
        style: NodeStyle {
            axis: Axis::Vertical,
            flex_grow: Some(1),
            padding_x: Some(28),
            padding_y: Some(24),
            animation: Some(nodes::fade_in()),
            ..NodeStyle::default()
        },
        children: vec![inner],
    }
}

fn header() -> UiNode {
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(2),
            ..NodeStyle::default()
        },
        vec![
            nodes::bold("Models, Providers & Cloud", TextSize::Xl, UiTone::Default),
            nodes::text(
                "Connect providers, choose models, and run threads anywhere",
                TextSize::Xs,
                UiTone::Muted,
            ),
        ],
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
    UiNode::Grid {
        columns: 3,
        gap: 10,
        children: view.state.providers.iter().map(|provider| provider_tile(view, provider.id.as_str(), provider.label.as_str(), provider.protocol.as_str(), providers::ready(provider))).collect(),
    }
}

fn provider_tile(view: &ProvidersView, id: &str, label: &str, protocol: &str, ready: bool) -> UiNode {
    let active = view
        .selected
        .as_ref()
        .map(|provider| provider.id == id)
        .unwrap_or(false);
    let item = UiNode::ListItem {
        id: format!("provider-{id}"),
        icon: Some("cpu".to_owned()),
        title: label.to_owned(),
        subtitle: Some(protocol.to_owned()),
        trailing: None,
        badge: badge_label(ready),
        active,
        service: SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "set_provider".to_owned(),
        payload: json!({ "provider_id": id }),
    };
    nodes::boxed(tile_style(active), vec![item])
}

fn badge_label(ready: bool) -> Option<String> {
    if ready {
        Some("Ready".to_owned())
    } else {
        Some("Key needed".to_owned())
    }
}

fn tile_style(active: bool) -> NodeStyle {
    NodeStyle {
        axis: Axis::Vertical,
        gap: Some(6),
        padding_x: Some(10),
        padding_y: Some(8),
        radius: Some(12),
        bg: Some(if active { SurfaceBg::Hover } else { SurfaceBg::Card }),
        border: Some(BorderSide::All),
        ..NodeStyle::default()
    }
}

fn config_card(view: &ProvidersView) -> UiNode {
    let Some(provider) = &view.selected else {
        return UiNode::Box {
            style: NodeStyle::default(),
            children: Vec::new(),
        };
    };
    let mut children = vec![config_header(view, provider)];
    children.push(model_dropdown(view, provider));
    if provider.requires_key {
        children.extend(key_inputs(provider));
    }
    children.push(base_url_input(provider));
    children.push(action_row(provider));
    let mut style = card_style(14, 18, 16);
    style.animation = Some(nodes::slide_up());
    nodes::boxed(style, children)
}

fn config_header(view: &ProvidersView, provider: &nacho_contracts::providers::ProviderPreset) -> UiNode {
    let active = view.state.active_provider_id == provider.id;
    let status = if providers::ready(provider) {
        nodes::badge("Ready", UiTone::Success)
    } else {
        nodes::badge("Key needed", UiTone::Warning)
    };
    let mut items = vec![
        nodes::bold(provider.label.as_str(), TextSize::Sm, UiTone::Default),
        nodes::text(provider.protocol.as_str(), TextSize::Xs, UiTone::Muted),
        status,
    ];
    if active {
        items.push(nodes::badge("Active", UiTone::Accent));
    }
    nodes::row(8, items)
}

fn model_dropdown(
    view: &ProvidersView,
    provider: &nacho_contracts::providers::ProviderPreset,
) -> UiNode {
    let active_model = if view.state.active_provider_id == provider.id {
        view.state.active_model.as_str()
    } else {
        ""
    };
    let current = if active_model.is_empty() {
        provider.models.first().map_or("Select a model", String::as_str)
    } else {
        active_model
    };
    let items = provider
        .models
        .iter()
        .map(|model| model_item(provider, model, active_model))
        .collect();
    Dropdown::new("settings-model-dd", current)
        .icon("sparkles")
        .variant(ButtonVariant::Secondary)
        .items(items)
        .build()
}

fn model_item(
    provider: &nacho_contracts::providers::ProviderPreset,
    model: &str,
    active_model: &str,
) -> DropdownItem {
    DropdownItem {
        id: format!("settings-model-{}-{model}", provider.id),
        label: model.to_owned(),
        subtitle: Some(provider.label.clone()),
        icon: Some("sparkles".to_owned()),
        badge: None,
        active: model == active_model,
        disabled: false,
        service: SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "set_model".to_owned(),
        payload: json!({ "provider_id": &provider.id, "model": model }),
    }
}

fn key_inputs(provider: &nacho_contracts::providers::ProviderPreset) -> Vec<UiNode> {
    let mut children = vec![UiNode::TextInput {
        field_id: format!("provider_api_key_{}", provider.id),
        placeholder: "Paste API key...".to_owned(),
        value: String::new(),
        icon: Some("key-round".to_owned()),
        shortcut_hint: None,
        masked: true,
        service: SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        submit_action: None,
    }];
    if let Some(masked) = &provider.masked_key {
        children.push(nodes::text(
            format!("Saved key: {masked}"),
            TextSize::Xs,
            UiTone::Muted,
        ));
    }
    children
}

fn base_url_input(provider: &nacho_contracts::providers::ProviderPreset) -> UiNode {
    UiNode::TextInput {
        field_id: format!("provider_base_url_{}", provider.id),
        placeholder: provider.default_base_url.clone(),
        value: provider.base_url_override.clone().unwrap_or_default(),
        icon: Some("link".to_owned()),
        shortcut_hint: None,
        masked: false,
        service: SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        submit_action: None,
    }
}

fn action_row(provider: &nacho_contracts::providers::ProviderPreset) -> UiNode {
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
        .label("Test Connection")
        .variant(ButtonVariant::Secondary)
        .payload(json!({ "provider_id": &provider.id }))
        .build();
    let mut buttons = vec![save, test];
    if provider.key_source == KeySource::Stored {
        buttons.push(
            Action::new("provider-clear", SERVICE, "clear_provider_key")
                .label("Clear Key")
                .variant(ButtonVariant::Ghost)
                .payload(json!({ "provider_id": &provider.id }))
                .build(),
        );
    }
    nodes::row(8, buttons)
}

fn runtimes_section(list: &ListRuntimesRes) -> UiNode {
    let subtitle = "Cloud & runtimes — sign in and switch targets";
    let mut children = vec![section_title("Runtimes", subtitle)];
    children.extend(list.runtimes.iter().map(|target| {
        runtime_row(
            target,
            list.default_runtime_id.as_str(),
            &list.onboarding,
        )
    }));
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(6),
            ..NodeStyle::default()
        },
        children,
    )
}

fn runtime_row(target: &RuntimeTarget, default_id: &str, onboarding: &CloudOnboardingState) -> UiNode {
    let dot = UiNode::StatusDot {
        tone: runtime_tone(target, onboarding),
        size: None,
    };
    let info = nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(2),
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        vec![
            nodes::row(
                6,
                vec![
                    nodes::icon(runtime::icon(target), 14, UiTone::Muted),
                    nodes::bold(target.label.as_str(), TextSize::Sm, UiTone::Default),
                ],
            ),
            nodes::text(target.description.as_str(), TextSize::Xs, UiTone::Muted),
        ],
    );
    let action = runtime_action(target, default_id);
    nodes::boxed(row_style(), vec![dot, info, action])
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
            .label("Sign in with Cloudflare")
            .variant(ButtonVariant::Primary)
            .build();
    }
    if target.id == default_id {
        return nodes::badge("Default", UiTone::Accent);
    }
    Action::new(&format!("runtime-default-{}", target.id), SERVICE, "set_default_runtime")
        .label("Set as default")
        .variant(ButtonVariant::Ghost)
        .payload(json!({ "runtime_id": &target.id }))
        .build()
}

fn projects_section(projects: &ProjectsView) -> UiNode {
    let mut children = vec![section_title(
        "Workspaces",
        "Local project folders power real files & Git",
    )];
    if projects.projects.is_empty() {
        children.push(nodes::text(
            "No workspaces yet — add a folder below.",
            TextSize::Xs,
            UiTone::Muted,
        ));
    }
    children.extend(projects.projects.iter().map(project_row));
    children.push(add_project_row());
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(8),
            ..NodeStyle::default()
        },
        children,
    )
}

fn project_row(project: &nacho_contracts::projects::ProjectInfo) -> UiNode {
    let info = nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(2),
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        vec![
            nodes::bold(project.name.as_str(), TextSize::Sm, UiTone::Default),
            nodes::text(project.root_path.as_str(), TextSize::Xs, UiTone::Muted),
        ],
    );
    let mut items = vec![nodes::icon("folder", 14, UiTone::Muted), info];
    if let Some(branch) = &project.git_branch {
        items.push(nodes::badge(branch.as_str(), UiTone::Accent));
    }
    nodes::boxed(row_style(), items)
}

fn add_project_row() -> UiNode {
    let input = UiNode::TextInput {
        field_id: "workspace_path".to_owned(),
        placeholder: "/path/to/project".to_owned(),
        value: String::new(),
        icon: Some("folder-plus".to_owned()),
        shortcut_hint: None,
        masked: false,
        service: SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        submit_action: Some("add_project".to_owned()),
    };
    let button = Action::new("project-add", SERVICE, "add_project")
        .icon("plus")
        .label("Add")
        .variant(ButtonVariant::Secondary)
        .fields(&["workspace_path"])
        .build();
    nodes::justify_row(8, Justify::Between, vec![input, button])
}

fn row_style() -> NodeStyle {
    NodeStyle {
        axis: Axis::Horizontal,
        align: Some(Align::Center),
        gap: Some(10),
        padding_x: Some(12),
        padding_y: Some(10),
        radius: Some(10),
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
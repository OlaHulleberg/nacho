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

pub(crate) async fn page<H: Host>(host: &H, studio: &StudioState) -> UiNode {
    let providers = providers::load_synced(host, &studio.selected_provider_id).await;
    let runtimes = runtime::list(host).await;
    let projects = projects::load(host).await;
    let mut children = Vec::new();
    if let Some(message) = &studio.status_banner {
        children.push(chat::banner(message));
    }
    children.extend(vec![
        header(),
        providers_section(&providers),
        UiNode::Divider,
        runtimes_section(&runtimes),
        UiNode::Divider,
        projects_section(&projects),
    ]);
    let inner = nodes::centered(680, 22, children);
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

fn header() -> UiNode {
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(4),
            ..NodeStyle::default()
        },
        vec![
            nodes::bold("Settings", TextSize::Xl, UiTone::Default),
            nodes::text(
                "Models, API keys, runtimes, and local workspaces.",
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

fn providers_section(view: &ProvidersView) -> UiNode {
    let mut children = vec![section_title("Models", "Select a provider to configure")];
    children.push(providers_grid(view));
    if let Some(provider) = &view.selected {
        children.push(config_card(view, provider));
    }
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(12),
            ..NodeStyle::default()
        },
        children,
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
    let badge = if providers::ready(provider) {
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
    let mut children = vec![config_header(view, provider), model_field(view, provider)];
    if provider.requires_key {
        children.push(key_field(provider));
    }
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
    field_group("Model", None, picker)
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
        "Runtimes",
        "Choose where new threads execute by default",
    )];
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
            gap: Some(8),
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
    let dot = UiNode::StatusDot {
        tone: runtime_tone(target, onboarding),
        size: Some(7),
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
                    nodes::icon(runtime::icon(target), 13, UiTone::Muted),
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
    .label("Set default")
    .variant(ButtonVariant::Ghost)
    .payload(json!({ "runtime_id": &target.id }))
    .build()
}

fn projects_section(projects: &ProjectsView) -> UiNode {
    let mut children = vec![section_title(
        "Workspaces",
        "Local folders with real file tools & Git diffs",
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
        items.push(nodes::badge(branch.as_str(), UiTone::Muted));
    }
    nodes::boxed(row_style(), items)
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

fn row_style() -> NodeStyle {
    NodeStyle {
        axis: Axis::Horizontal,
        align: Some(Align::Center),
        gap: Some(10),
        padding_x: Some(14),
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

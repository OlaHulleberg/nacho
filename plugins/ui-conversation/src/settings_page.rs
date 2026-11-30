use nacho_contracts::projects::ProjectInfo;
use nacho_contracts::providers::ProviderPreset;
use nacho_contracts::runtime::{
    ListRuntimesRes, RuntimeDeployPlan, RuntimeDeployResource, RuntimeDeployedResource,
    RuntimeDeploymentInventory, RuntimeReadiness, RuntimeTarget,
};
use nacho_contracts::services;
use nacho_contracts::ui::{
    Align, Axis, BorderSide, ButtonVariant, DropdownItem, DropdownPin, Justify, MenuDivider,
    NodeStyle, SurfaceBg, TextSize, UiNode, UiTone, WindowRegion,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::chat;
use crate::host::{Host, call_json};
use crate::manifest::{ID, SERVICE};
use crate::nodes::{self, Action, Dropdown};
use crate::projects::{self, ProjectsView};
use crate::providers::{self, ProvidersView};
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
    let providers = providers::load(host, &studio.selected_provider_id).await;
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
    let mut children = vec![section_title(
        "Models & Providers",
        "Connect your model providers and choose your default coding model.",
    )];
    if view.state.providers.is_empty() {
        children.push(empty_providers_card());
    } else {
        if view.state.ready && !view.state.active_model.is_empty() {
            children.push(default_model_card(view));
        }
        let connected: Vec<&ProviderPreset> = view
            .state
            .providers
            .iter()
            .filter(|provider| providers::ready(provider))
            .collect();
        let available: Vec<&ProviderPreset> = view
            .state
            .providers
            .iter()
            .filter(|provider| !providers::ready(provider))
            .collect();
        if !connected.is_empty() {
            children.push(provider_group(
                &format!("CONNECTED · {}", connected.len()),
                view,
                &connected,
                true,
            ));
        }
        if !available.is_empty() {
            children.push(provider_group("AVAILABLE", view, &available, false));
        }
    }
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(18),
            ..NodeStyle::default()
        },
        children,
    )
}

fn empty_providers_card() -> UiNode {
    UiNode::Card {
        title: Some("No provider plugins".to_owned()),
        tone: UiTone::Warning,
        children: vec![nodes::text(
            "Enable or load a model provider plugin from Plugins to get started.",
            TextSize::Sm,
            UiTone::Muted,
        )],
    }
}

fn default_model_card(view: &ProvidersView) -> UiNode {
    let label = providers::model_label(&view.state);
    let icon = providers::active_provider_icon(&view.state);
    let picker = Dropdown::new("settings-default-model-dd", label.as_str())
        .icon(icon.as_deref().unwrap_or("sparkles"))
        .variant(ButtonVariant::Secondary)
        .items(chat::model_choice_items(view, "settings-default"))
        .build();
    let copy = nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(2),
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        vec![
            nodes::bold("Default model", TextSize::Sm, UiTone::Default),
            nodes::text(
                "Used for new threads and subagents",
                TextSize::Xs,
                UiTone::Muted,
            ),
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
                padding_y: Some(14),
                gap: Some(12),
                ..NodeStyle::default()
            },
            vec![copy, picker],
        )],
    )
}

fn provider_group(
    heading: &str,
    view: &ProvidersView,
    items: &[&ProviderPreset],
    connected: bool,
) -> UiNode {
    let mut rows = Vec::new();
    for (idx, provider) in items.iter().enumerate() {
        if idx > 0 {
            rows.push(UiNode::Divider);
        }
        rows.push(provider_row(view, provider, connected));
    }
    let label = nodes::boxed(
        NodeStyle {
            padding_x: Some(4),
            ..NodeStyle::default()
        },
        vec![nodes::bold(heading, TextSize::Xs, UiTone::Muted)],
    );
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(8),
            ..NodeStyle::default()
        },
        vec![label, nodes::boxed(settings_group_style(), rows)],
    )
}

fn provider_row(view: &ProvidersView, provider: &ProviderPreset, connected: bool) -> UiNode {
    let expanded = view
        .selected
        .as_ref()
        .is_some_and(|current| current.id == provider.id);
    let is_active = connected && view.state.active_provider_id == provider.id;
    let mut blocks = vec![provider_row_header(
        view, provider, connected, is_active, expanded,
    )];
    if expanded {
        blocks.push(if connected {
            connected_panel(view, provider, is_active)
        } else {
            connect_panel(provider)
        });
    }
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            ..NodeStyle::default()
        },
        blocks,
    )
}

fn provider_icon_tile(provider: &ProviderPreset, connected: bool) -> UiNode {
    let icon_tone = if connected {
        UiTone::Default
    } else {
        UiTone::Muted
    };
    nodes::boxed(
        NodeStyle {
            width: Some(32),
            height: Some(32),
            radius: Some(8),
            bg: Some(SurfaceBg::Card),
            border: Some(BorderSide::All),
            align: Some(Align::Center),
            justify: Some(Justify::Center),
            ..NodeStyle::default()
        },
        vec![nodes::icon(
            provider.icon.as_deref().unwrap_or("sparkles"),
            15,
            icon_tone,
        )],
    )
}

fn provider_row_right(connected: bool, expanded: bool) -> UiNode {
    let chevron = if expanded {
        "chevron-down"
    } else {
        "chevron-right"
    };
    let mut right = Vec::new();
    if connected {
        right.push(UiNode::StatusDot {
            tone: UiTone::Success,
            size: Some(6),
        });
    } else {
        let hint = if expanded { "Cancel" } else { "Connect" };
        right.push(nodes::text(hint, TextSize::Xs, UiTone::Muted));
    }
    right.push(nodes::icon(chevron, 14, UiTone::Muted));
    nodes::row(8, right)
}

fn provider_row_header(
    view: &ProvidersView,
    provider: &ProviderPreset,
    connected: bool,
    is_active: bool,
    expanded: bool,
) -> UiNode {
    let icon_tile = provider_icon_tile(provider, connected);
    let mut title_row = vec![nodes::bold(
        provider.label.as_str(),
        TextSize::Sm,
        UiTone::Default,
    )];
    if is_active {
        title_row.push(nodes::badge("Active", UiTone::Success));
    }
    let subtitle = provider_row_subtitle(view, provider, connected, is_active);
    let info = nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(2),
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        vec![
            nodes::row(8, title_row),
            nodes::text(subtitle, TextSize::Xs, UiTone::Muted),
        ],
    );
    let right = provider_row_right(connected, expanded);
    UiNode::Clickable {
        id: format!("provider-{}", provider.id),
        style: NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            justify: Some(Justify::Between),
            gap: Some(12),
            padding_x: Some(16),
            padding_y: Some(13),
            ..NodeStyle::default()
        },
        active: expanded,
        service: SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "set_provider".to_owned(),
        payload: json!({ "provider_id": &provider.id }),
        children: vec![nodes::row(12, vec![icon_tile, info]), right],
        context_menu: Vec::new(),
    }
}

fn provider_row_subtitle(
    view: &ProvidersView,
    provider: &ProviderPreset,
    connected: bool,
    is_active: bool,
) -> String {
    if !connected {
        return if provider.requires_key {
            "API key required".to_owned()
        } else {
            "Local endpoint".to_owned()
        };
    }
    let mut parts = Vec::new();
    if is_active && !view.state.active_model.is_empty() {
        parts.push(
            providers::split_model_display(&view.state.active_model)
                .0
                .to_owned(),
        );
    }
    parts.push(format!("{} models", provider.models.len()));
    if let Some(masked) = provider.masked_key.as_deref() {
        parts.push(masked.to_owned());
    }
    parts.join(" · ")
}

fn expanded_panel_style() -> NodeStyle {
    NodeStyle {
        axis: Axis::Vertical,
        gap: Some(14),
        padding_x: Some(16),
        padding_y: Some(16),
        bg: Some(SurfaceBg::Code),
        border: Some(BorderSide::Top),
        animation: Some(nodes::slide_up()),
        ..NodeStyle::default()
    }
}

fn connected_panel(view: &ProvidersView, provider: &ProviderPreset, is_active: bool) -> UiNode {
    let mut children = vec![model_field(view, provider)];
    if provider.requires_key {
        children.push(update_key_field(provider));
    }
    children.push(custom_endpoint_disclosure(provider));
    children.push(connected_footer(provider, is_active));
    nodes::boxed(expanded_panel_style(), children)
}

fn connect_panel(provider: &ProviderPreset) -> UiNode {
    let children = if provider.requires_key {
        vec![
            connect_key_field(provider),
            custom_endpoint_disclosure(provider),
        ]
    } else {
        vec![connect_endpoint_field(provider)]
    };
    nodes::boxed(expanded_panel_style(), children)
}

fn connect_key_field(provider: &ProviderPreset) -> UiNode {
    let key_field = format!("provider_api_key_{}", provider.id);
    let url_field = format!("provider_base_url_{}", provider.id);
    let input = nodes::boxed(
        NodeStyle {
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        vec![UiNode::TextInput {
            field_id: key_field.clone(),
            placeholder: "Paste API key...".to_owned(),
            value: String::new(),
            icon: Some("key-round".to_owned()),
            shortcut_hint: None,
            masked: true,
            service: SERVICE.to_owned(),
            plugin_id: ID.to_owned(),
            submit_action: Some("save_provider".to_owned()),
        }],
    );
    let connect = Action::new("provider-save", SERVICE, "save_provider")
        .icon("plug")
        .label("Connect")
        .variant(ButtonVariant::Primary)
        .payload(json!({ "provider_id": &provider.id }))
        .fields(&[&key_field, &url_field])
        .build();
    field_group(
        "API Key",
        Some("Models load automatically once connected".to_owned()),
        nodes::row(8, vec![input, connect]),
    )
}

fn connect_endpoint_field(provider: &ProviderPreset) -> UiNode {
    let url_field = format!("provider_base_url_{}", provider.id);
    let value = provider
        .base_url_override
        .clone()
        .unwrap_or_else(|| provider.default_base_url.clone());
    let input = nodes::boxed(
        NodeStyle {
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        vec![UiNode::TextInput {
            field_id: url_field.clone(),
            placeholder: provider.default_base_url.clone(),
            value,
            icon: Some("link".to_owned()),
            shortcut_hint: None,
            masked: false,
            service: SERVICE.to_owned(),
            plugin_id: ID.to_owned(),
            submit_action: Some("save_provider".to_owned()),
        }],
    );
    let connect = Action::new("provider-save", SERVICE, "save_provider")
        .icon("plug")
        .label("Connect")
        .variant(ButtonVariant::Primary)
        .payload(json!({ "provider_id": &provider.id }))
        .fields(&[&url_field])
        .build();
    field_group(
        "Endpoint URL",
        Some("Connects and discovers available models".to_owned()),
        nodes::row(8, vec![input, connect]),
    )
}

fn update_key_field(provider: &ProviderPreset) -> UiNode {
    let key_field = format!("provider_api_key_{}", provider.id);
    let url_field = format!("provider_base_url_{}", provider.id);
    let hint = provider
        .masked_key
        .as_deref()
        .map(|masked| format!("Saved · {masked}"));
    let input = nodes::boxed(
        NodeStyle {
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        vec![UiNode::TextInput {
            field_id: key_field.clone(),
            placeholder: "Enter new API key to replace...".to_owned(),
            value: String::new(),
            icon: Some("key-round".to_owned()),
            shortcut_hint: None,
            masked: true,
            service: SERVICE.to_owned(),
            plugin_id: ID.to_owned(),
            submit_action: Some("save_provider".to_owned()),
        }],
    );
    let update = Action::new("provider-save", SERVICE, "save_provider")
        .label("Update")
        .variant(ButtonVariant::Secondary)
        .payload(json!({ "provider_id": &provider.id }))
        .fields(&[&key_field, &url_field])
        .build();
    field_group("API Key", hint, nodes::row(8, vec![input, update]))
}

fn custom_endpoint_disclosure(provider: &ProviderPreset) -> UiNode {
    let url_field = format!("provider_base_url_{}", provider.id);
    let key_field = format!("provider_api_key_{}", provider.id);
    let input = nodes::boxed(
        NodeStyle {
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        vec![UiNode::TextInput {
            field_id: url_field.clone(),
            placeholder: provider.default_base_url.clone(),
            value: provider.base_url_override.clone().unwrap_or_default(),
            icon: Some("link".to_owned()),
            shortcut_hint: None,
            masked: false,
            service: SERVICE.to_owned(),
            plugin_id: ID.to_owned(),
            submit_action: None,
        }],
    );
    let mut row_items = vec![input];
    if providers::ready(provider) {
        row_items.push(
            Action::new("provider-save-url", SERVICE, "save_provider")
                .label("Save")
                .variant(ButtonVariant::Secondary)
                .payload(json!({ "provider_id": &provider.id }))
                .fields(&[&key_field, &url_field])
                .build(),
        );
    }
    UiNode::Collapsible {
        id: format!("provider-advanced-{}", provider.id),
        title: "Custom endpoint".to_owned(),
        subtitle: None,
        trailing: None,
        icon: Some("link".to_owned()),
        tone: UiTone::Muted,
        default_open: provider.base_url_override.is_some(),
        live: false,
        children: vec![field_group(
            "Base URL",
            Some("Optional".to_owned()),
            nodes::row(8, row_items),
        )],
    }
}

fn connected_footer(provider: &ProviderPreset, is_active: bool) -> UiNode {
    let mut left = Vec::new();
    if !is_active
        && let Some(first_model) = provider.models.first()
    {
        left.push(
            Action::new("provider-set-default", SERVICE, "set_model")
                .icon("check")
                .label("Set as default")
                .variant(ButtonVariant::Primary)
                .payload(json!({ "provider_id": &provider.id, "model": first_model }))
                .build(),
        );
    }
    left.push(
        Action::new("provider-test", SERVICE, "test_provider")
            .icon("zap")
            .label("Test connection")
            .variant(ButtonVariant::Secondary)
            .payload(json!({ "provider_id": &provider.id }))
            .build(),
    );
    let disconnect = Action::new("provider-clear", SERVICE, "clear_provider_key")
        .icon("trash")
        .label("Disconnect")
        .variant(ButtonVariant::Danger)
        .payload(json!({ "provider_id": &provider.id }))
        .build();
    nodes::justify_row(8, Justify::Between, vec![nodes::row(8, left), disconnect])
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
        .map(|model| model_item(view, provider, model, active_model))
        .collect();
    let picker = Dropdown::new("settings-model-dd", current)
        .variant(ButtonVariant::Secondary)
        .items(items)
        .side_panel(crate::chat::reasoning_side_panel(view))
        .build();
    let refresh = Action::new("provider-refresh-models", SERVICE, "refresh_models")
        .icon("refresh-cw")
        .label(&format!("Refresh ({})", provider.models.len()))
        .variant(ButtonVariant::Ghost)
        .payload(json!({ "provider_id": &provider.id }))
        .build();
    let top = nodes::justify_row(
        8,
        Justify::Between,
        vec![nodes::bold("Model", TextSize::Xs, UiTone::Default), refresh],
    );
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(6),
            ..NodeStyle::default()
        },
        vec![top, picker],
    )
}

fn model_item(
    view: &ProvidersView,
    provider: &ProviderPreset,
    model: &str,
    active_model: &str,
) -> DropdownItem {
    let (label, vendor) = providers::split_model_display(model);
    let pinned = providers::is_pinned(&view.pinned, &provider.id, model);
    let payload = json!({ "provider_id": &provider.id, "model": model });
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
        payload: payload.clone(),
        pin: Some(DropdownPin {
            pinned,
            action_id: "toggle_pin_model".to_owned(),
            payload,
        }),
    }
}

fn runtimes_section(list: &ListRuntimesRes) -> UiNode {
    let mut rows = Vec::new();
    for (idx, target) in list.runtimes.iter().enumerate() {
        if idx > 0 {
            rows.push(UiNode::Divider);
        }
        rows.push(runtime_row(target, list.default_runtime_id.as_str()));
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
                "Choose where new threads execute by default. Any runtime plugin can register a host here.",
            ),
            group,
        ],
    )
}

fn runtime_row(target: &RuntimeTarget, default_id: &str) -> UiNode {
    let detail = runtime_description(target);
    let title_items = vec![
        UiNode::StatusDot {
            tone: runtime_tone(target),
            size: Some(6),
        },
        nodes::icon(runtime::icon(target), 14, UiTone::Muted),
        nodes::bold(target.label.as_str(), TextSize::Sm, UiTone::Default),
    ];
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
    let header = nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            gap: Some(12),
            padding_x: Some(16),
            padding_y: Some(14),
            ..NodeStyle::default()
        },
        vec![info, action],
    );
    let mut blocks = vec![header];
    if let Some(plan) = target.deploy_plan.as_ref() {
        blocks.push(runtime_deploy_plan_panel(target, plan));
    } else if target.readiness == RuntimeReadiness::Ready
        && let Some(inventory) = target.inventory.as_ref()
    {
        blocks.push(runtime_inventory_panel(target, inventory));
    }
    if blocks.len() == 1 {
        return blocks.remove(0);
    }
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            ..NodeStyle::default()
        },
        blocks,
    )
}

fn runtime_deploy_plan_panel(target: &RuntimeTarget, plan: &RuntimeDeployPlan) -> UiNode {
    let mut children = vec![
        nodes::bold(plan.title.as_str(), TextSize::Sm, UiTone::Default),
        nodes::text(plan.summary.as_str(), TextSize::Xs, UiTone::Muted),
    ];
    if !plan.resources.is_empty() {
        let rows = plan
            .resources
            .iter()
            .map(deploy_resource_row)
            .collect::<Vec<_>>();
        children.push(nodes::boxed(
            NodeStyle {
                axis: Axis::Vertical,
                gap: Some(6),
                padding_x: Some(12),
                padding_y: Some(10),
                radius: Some(8),
                bg: Some(SurfaceBg::Card),
                border: Some(BorderSide::All),
                ..NodeStyle::default()
            },
            rows,
        ));
    }
    for note in &plan.cost_notes {
        children.push(nodes::row(
            6,
            vec![
                nodes::icon("info", 12, UiTone::Muted),
                nodes::text(note.as_str(), TextSize::Xs, UiTone::Muted),
            ],
        ));
    }
    children.push(deploy_plan_actions(target, plan));
    nodes::boxed(expanded_panel_style(), children)
}

fn deploy_resource_row(res: &RuntimeDeployResource) -> UiNode {
    let left = nodes::boxed(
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
                    nodes::badge(res.kind.as_str(), UiTone::Muted),
                    nodes::bold(res.name.as_str(), TextSize::Xs, UiTone::Default),
                ],
            ),
            nodes::text(res.spec.as_str(), TextSize::Xs, UiTone::Muted),
        ],
    );
    nodes::justify_row(
        10,
        Justify::Between,
        vec![
            left,
            nodes::text(res.cost_estimate.as_str(), TextSize::Xs, UiTone::Default),
        ],
    )
}

fn deploy_plan_actions(target: &RuntimeTarget, plan: &RuntimeDeployPlan) -> UiNode {
    let mut buttons = vec![
        Action::new(
            &format!("runtime-confirm-deploy-{}", target.id),
            &target.service,
            &plan.confirm_action,
        )
        .plugin_id(&target.plugin_id)
        .icon("check")
        .label(&plan.confirm_label)
        .variant(ButtonVariant::Primary)
        .disabled(target.readiness == RuntimeReadiness::SettingUp)
        .build(),
    ];
    if let Some(cancel) = plan.cancel_action.as_deref() {
        buttons.push(
            Action::new(
                &format!("runtime-cancel-deploy-{}", target.id),
                &target.service,
                cancel,
            )
            .plugin_id(&target.plugin_id)
            .label("Cancel")
            .variant(ButtonVariant::Ghost)
            .build(),
        );
    }
    nodes::row(8, buttons)
}

fn runtime_inventory_panel(
    target: &RuntimeTarget,
    inventory: &RuntimeDeploymentInventory,
) -> UiNode {
    let mut children = vec![inventory_summary_row(target, inventory)];
    if let Some(endpoint) = inventory.endpoint.as_deref().filter(|s| !s.is_empty()) {
        children.push(nodes::row(
            6,
            vec![
                nodes::icon("globe", 12, UiTone::Muted),
                nodes::text(endpoint, TextSize::Xs, UiTone::Muted),
            ],
        ));
    }
    if !inventory.resources.is_empty() {
        let rows = inventory
            .resources
            .iter()
            .map(deployed_resource_row)
            .collect::<Vec<_>>();
        children.push(nodes::boxed(
            NodeStyle {
                axis: Axis::Vertical,
                gap: Some(6),
                padding_x: Some(12),
                padding_y: Some(10),
                radius: Some(8),
                bg: Some(SurfaceBg::Card),
                border: Some(BorderSide::All),
                ..NodeStyle::default()
            },
            rows,
        ));
    }
    if let Some(note) = inventory.note.as_deref().filter(|s| !s.is_empty()) {
        children.push(nodes::text(note, TextSize::Xs, UiTone::Muted));
    }
    nodes::boxed(expanded_panel_style(), children)
}

fn inventory_summary_row(
    target: &RuntimeTarget,
    inventory: &RuntimeDeploymentInventory,
) -> UiNode {
    let active_tone = if inventory.active_instances > 0 {
        UiTone::Success
    } else {
        UiTone::Muted
    };
    let stats = nodes::row(
        8,
        vec![
            nodes::bold("Deployed by Nacho", TextSize::Xs, UiTone::Default),
            nodes::badge(
                format!("{} active", inventory.active_instances),
                active_tone,
            ),
            nodes::badge(
                format!("{} standby", inventory.standby_instances),
                UiTone::Muted,
            ),
        ],
    );
    let mut actions = Vec::new();
    if let Some(sleep_action) = inventory.sleep_all_action.as_deref()
        && inventory.active_instances > 0
    {
        actions.push(
            Action::new(
                &format!("runtime-sleep-all-{}", target.id),
                &target.service,
                sleep_action,
            )
            .plugin_id(&target.plugin_id)
            .icon("moon")
            .label("Sleep active")
            .variant(ButtonVariant::Ghost)
            .build(),
        );
    }
    if let Some(refresh) = inventory.refresh_action.as_deref() {
        actions.push(
            Action::new(
                &format!("runtime-refresh-{}", target.id),
                &target.service,
                refresh,
            )
            .plugin_id(&target.plugin_id)
            .icon("refresh-cw")
            .label("Refresh")
            .variant(ButtonVariant::Ghost)
            .build(),
        );
    }
    nodes::justify_row(8, Justify::Between, vec![stats, nodes::row(4, actions)])
}

fn deployed_resource_row(res: &RuntimeDeployedResource) -> UiNode {
    let tone = parse_tone(&res.tone);
    let mut info = vec![nodes::row(
        6,
        vec![
            UiNode::StatusDot {
                tone,
                size: Some(6),
            },
            nodes::badge(res.kind.as_str(), UiTone::Muted),
            nodes::bold(res.name.as_str(), TextSize::Xs, UiTone::Default),
        ],
    )];
    if let Some(detail) = res.detail.as_deref().filter(|s| !s.is_empty()) {
        info.push(nodes::text(detail, TextSize::Xs, UiTone::Muted));
    }
    let left = nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(2),
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        info,
    );
    nodes::justify_row(
        10,
        Justify::Between,
        vec![left, nodes::text(res.status.as_str(), TextSize::Xs, tone)],
    )
}

fn parse_tone(name: &str) -> UiTone {
    match name {
        "success" => UiTone::Success,
        "warning" => UiTone::Warning,
        "danger" => UiTone::Danger,
        "accent" => UiTone::Accent,
        _ => UiTone::Muted,
    }
}

fn runtime_description(target: &RuntimeTarget) -> String {
    match target.status_detail.as_deref().filter(|s| !s.trim().is_empty()) {
        Some(detail) if !target.description.is_empty() => {
            format!("{detail} · {}", target.description)
        }
        Some(detail) => detail.to_owned(),
        None => target.description.clone(),
    }
}

fn runtime_tone(target: &RuntimeTarget) -> UiTone {
    match target.readiness {
        RuntimeReadiness::Ready => UiTone::Success,
        RuntimeReadiness::Error => UiTone::Danger,
        RuntimeReadiness::NeedsAuth | RuntimeReadiness::SettingUp => UiTone::Warning,
    }
}

fn runtime_action(target: &RuntimeTarget, default_id: &str) -> UiNode {
    if target.readiness != RuntimeReadiness::Ready
        && target.deploy_plan.is_some()
    {
        return nodes::badge("Reviewing plan", UiTone::Accent);
    }
    if target.readiness != RuntimeReadiness::Ready
        && let Some(action) = target.connect_action.as_deref()
    {
        let label = target.connect_label.as_deref().unwrap_or("Connect");
        return Action::new(
            &format!("runtime-connect-{}", target.id),
            &target.service,
            action,
        )
        .plugin_id(&target.plugin_id)
        .icon(runtime::icon(target))
        .label(label)
        .variant(ButtonVariant::Primary)
        .disabled(target.readiness == RuntimeReadiness::SettingUp)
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
    if target.readiness == RuntimeReadiness::Ready
        && let Some(action) = target.disconnect_action.as_deref()
    {
        let disconnect = Action::new(
            &format!("runtime-disconnect-{}", target.id),
            &target.service,
            action,
        )
        .plugin_id(&target.plugin_id)
        .icon("log-out")
        .label("Disconnect")
        .variant(ButtonVariant::Danger)
        .build();
        return nodes::row(8, vec![primary, disconnect]);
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

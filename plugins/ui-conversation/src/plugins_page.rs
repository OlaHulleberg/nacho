use nacho_contracts::services;
use nacho_contracts::ui::{
    Align, Axis, BorderSide, ButtonVariant, Justify, NodeStyle, SurfaceBg, TextSize, UiNode,
    UiTone, WindowRegion,
};
use serde::Deserialize;
use serde_json::json;

use crate::host::Host;
use crate::manifest::{ID, SERVICE};
use crate::nodes::{self, Action};
use crate::state::StudioState;

#[derive(Debug, Clone, Default, Deserialize)]
struct KernelStatus {
    #[serde(default)]
    plugins: Vec<PluginRow>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct PluginRow {
    id: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    provides: Vec<String>,
    #[serde(default)]
    state: serde_json::Value,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct CatalogItem {
    id: String,
    name: String,
    #[serde(default)]
    tagline: String,
    category: String,
    icon: String,
    version: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct CatalogRes {
    #[serde(default)]
    items: Vec<CatalogItem>,
    #[serde(default)]
    installed_ids: Vec<String>,
}

struct CapabilityMeta {
    title: &'static str,
    summary: &'static str,
    icon: &'static str,
    settings_tab: &'static str,
}

pub(crate) async fn page<H: Host>(host: &H, studio: &StudioState) -> UiNode {
    let status = status(host).await;
    let catalog = catalog(host).await;
    let user_wasm: Vec<&PluginRow> = status
        .plugins
        .iter()
        .filter(|row| is_user_extension(row))
        .collect();
    let installed_catalog: Vec<&CatalogItem> = catalog
        .items
        .iter()
        .filter(|item| catalog.installed_ids.iter().any(|id| id == &item.id))
        .collect();
    let capabilities: Vec<&PluginRow> = status
        .plugins
        .iter()
        .filter(|row| is_capability(row))
        .collect();
    let system: Vec<&PluginRow> = status
        .plugins
        .iter()
        .filter(|row| is_system(row))
        .collect();
    let ext_count = user_wasm.len() + installed_catalog.len();
    let children = vec![
        extensions_section(&user_wasm, &installed_catalog),
        capabilities_section(&capabilities),
        system_disclosure(&system),
    ];
    let scroll = UiNode::Scroll {
        id: "plugins-scroll".to_owned(),
        style: NodeStyle {
            axis: Axis::Vertical,
            flex_grow: Some(1),
            padding_x: Some(32),
            padding_y: Some(24),
            animation: Some(nodes::fade_in()),
            ..NodeStyle::default()
        },
        children: vec![nodes::centered(820, 22, children)],
    };
    nodes::stage(vec![
        top_bar(ext_count, status.plugins.len(), studio.sidebar_open),
        scroll,
    ])
}

async fn status<H: Host>(host: &H) -> KernelStatus {
    host.call(services::KERNEL_CONTROL, "status", serde_json::Value::Null)
        .await
        .ok()
        .and_then(|value| serde_json::from_value(value).ok())
        .unwrap_or_default()
}

async fn catalog<H: Host>(host: &H) -> CatalogRes {
    host.call(
        services::MARKETPLACE,
        "catalog",
        json!({ "query": "", "category": null }),
    )
    .await
    .ok()
    .and_then(|value| serde_json::from_value(value).ok())
    .unwrap_or_default()
}

fn is_capability(row: &PluginRow) -> bool {
    row.id.starts_with("nacho.provider.")
        || row.id == "nacho.runtime.local"
        || row.id == "nacho.runtime.cloudflare"
}

fn is_system(row: &PluginRow) -> bool {
    row.id.starts_with("nacho.") && !is_capability(row)
}

fn is_user_extension(row: &PluginRow) -> bool {
    !is_capability(row) && !is_system(row)
}

fn is_active(row: &PluginRow) -> bool {
    row.state.as_str() == Some("Active")
}

fn is_failed(row: &PluginRow) -> bool {
    row.state.get("Failed").is_some()
}

fn top_bar(extensions: usize, total: usize, sidebar_open: bool) -> UiNode {
    let count = if extensions == 1 {
        "1 installed".to_owned()
    } else {
        format!("{extensions} installed")
    };
    let mut left_items = Vec::new();
    if !sidebar_open {
        left_items.push(UiNode::WindowControls);
    }
    left_items.push(nodes::bold("Plugins", TextSize::Sm, UiTone::Default));
    left_items.push(nodes::badge(
        count,
        if extensions > 0 {
            UiTone::Success
        } else {
            UiTone::Muted
        },
    ));
    left_items.push(nodes::text(
        format!("{total} modules"),
        TextSize::Xs,
        UiTone::Muted,
    ));
    let left = nodes::row(8, left_items);
    let browse = Action::new("plugins-browse", "service.ui.shell", "set_view")
        .icon("store")
        .label("Browse Marketplace")
        .variant(ButtonVariant::Secondary)
        .payload(json!({ "view": "marketplace" }))
        .build();
    let back = Action::new("plugins-back", "service.ui.shell", "set_view")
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
        vec![left, nodes::row(6, vec![browse, back])],
    )
}

fn extensions_section(wasm: &[&PluginRow], catalog: &[&CatalogItem]) -> UiNode {
    let subtitle = nodes::text(
        "WASM plugins, themes, and tools added from Marketplace",
        TextSize::Xs,
        UiTone::Muted,
    );
    let mut rows = Vec::new();
    if wasm.is_empty() && catalog.is_empty() {
        rows.push(empty_extensions_row());
    } else {
        for (idx, row) in wasm.iter().enumerate() {
            if idx > 0 {
                rows.push(UiNode::Divider);
            }
            rows.push(wasm_extension_row(row));
        }
        for (idx, item) in catalog.iter().enumerate() {
            if idx > 0 || !wasm.is_empty() {
                rows.push(UiNode::Divider);
            }
            rows.push(catalog_extension_row(item));
        }
    }
    vertical(
        10,
        vec![
            section_title("Installed Extensions", subtitle),
            nodes::boxed(group_style(), rows),
        ],
    )
}

fn empty_extensions_row() -> UiNode {
    let copy = nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(3),
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        vec![
            nodes::bold("No extensions installed yet", TextSize::Sm, UiTone::Default),
            nodes::text(
                "Hot-load signed WASM Component plugins, themes, or coding tools from the Marketplace.",
                TextSize::Xs,
                UiTone::Muted,
            ),
        ],
    );
    let explore = Action::new("plugins-explore", "service.ui.shell", "set_view")
        .icon("store")
        .label("Explore")
        .variant(ButtonVariant::Secondary)
        .payload(json!({ "view": "marketplace" }))
        .build();
    nodes::boxed(row_style(16, 14), vec![icon_tile("puzzle"), copy, explore])
}

fn wasm_extension_row(row: &PluginRow) -> UiNode {
    let info = nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(3),
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        vec![
            nodes::row(
                6,
                vec![
                    UiNode::StatusDot {
                        tone: tone(row),
                        size: Some(6),
                    },
                    nodes::bold(row.id.as_str(), TextSize::Sm, UiTone::Default),
                    nodes::badge("WASM", UiTone::Muted),
                ],
            ),
            nodes::text(
                format!("v{} · {}", row.version, provides_label(row)),
                TextSize::Xs,
                UiTone::Muted,
            ),
        ],
    );
    let toggle = UiNode::ToggleSwitch {
        id: format!("plugin-{}", row.id),
        label: None,
        checked: is_active(row),
        service: SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "unload_plugin".to_owned(),
        payload: json!({ "plugin_id": &row.id }),
    };
    nodes::boxed(row_style(16, 12), vec![icon_tile("puzzle"), info, toggle])
}

fn catalog_extension_row(item: &CatalogItem) -> UiNode {
    let info = nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(3),
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        vec![
            nodes::row(
                6,
                vec![
                    nodes::bold(item.name.as_str(), TextSize::Sm, UiTone::Default),
                    nodes::badge(item.category.as_str(), UiTone::Muted),
                ],
            ),
            nodes::text(
                if item.tagline.is_empty() {
                    format!("v{}", item.version)
                } else {
                    item.tagline.clone()
                },
                TextSize::Xs,
                UiTone::Muted,
            ),
        ],
    );
    let remove = Action::new(
        &format!("plugin-remove-{}", item.id),
        services::MARKETPLACE,
        "remove_catalog",
    )
    .label("Remove")
    .variant(ButtonVariant::Ghost)
    .plugin_id("nacho.marketplace")
    .payload(json!({ "id": &item.id }))
    .build();
    nodes::boxed(row_style(16, 12), vec![icon_tile(&item.icon), info, remove])
}

fn capabilities_section(rows: &[&PluginRow]) -> UiNode {
    let subtitle = nodes::text(
        "Built-in model providers and execution runtimes",
        TextSize::Xs,
        UiTone::Muted,
    );
    let mut children = vec![section_title("Providers & Runtimes", subtitle)];
    if !rows.is_empty() {
        children.push(UiNode::Grid {
            columns: 2,
            gap: 10,
            children: rows.iter().map(|row| capability_card(row)).collect(),
        });
    }
    vertical(10, children)
}

fn capability_card(row: &PluginRow) -> UiNode {
    let meta = capability_meta(&row.id);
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
                    UiNode::StatusDot {
                        tone: tone(row),
                        size: Some(6),
                    },
                    nodes::bold(meta.title, TextSize::Sm, UiTone::Default),
                ],
            ),
            nodes::text(meta.summary, TextSize::Xs, UiTone::Muted),
        ],
    );
    let configure = Action::new(
        &format!("plugin-config-{}", row.id),
        SERVICE,
        "set_settings_tab",
    )
    .label("Configure")
    .variant(ButtonVariant::Ghost)
    .payload(json!({ "tab": meta.settings_tab }))
    .build();
    nodes::boxed(
        card_row_style(12, 14, 10),
        vec![icon_tile(meta.icon), info, configure],
    )
}

fn capability_meta(id: &str) -> CapabilityMeta {
    match id {
        "nacho.provider.anthropic" => CapabilityMeta {
            title: "Anthropic",
            summary: "Claude models via Anthropic API",
            icon: "provider-anthropic",
            settings_tab: "models",
        },
        "nacho.provider.deepseek" => CapabilityMeta {
            title: "DeepSeek",
            summary: "DeepSeek V3 & reasoning models",
            icon: "provider-deepseek",
            settings_tab: "models",
        },
        "nacho.provider.gemini" => CapabilityMeta {
            title: "Google Gemini",
            summary: "Gemini models via Google AI",
            icon: "provider-gemini",
            settings_tab: "models",
        },
        "nacho.provider.ollama" => CapabilityMeta {
            title: "Ollama",
            summary: "Local open-weight models",
            icon: "provider-ollama",
            settings_tab: "models",
        },
        "nacho.provider.openai" => CapabilityMeta {
            title: "OpenAI",
            summary: "GPT & reasoning models",
            icon: "provider-openai",
            settings_tab: "models",
        },
        "nacho.provider.openrouter" => CapabilityMeta {
            title: "OpenRouter",
            summary: "350+ models with one API key",
            icon: "provider-openrouter",
            settings_tab: "models",
        },
        "nacho.runtime.local" => CapabilityMeta {
            title: "This machine",
            summary: "Direct local files, shell & Git",
            icon: "laptop",
            settings_tab: "runtimes",
        },
        "nacho.runtime.cloudflare" => CapabilityMeta {
            title: "Cloudflare",
            summary: "Remote durable Workers runtime",
            icon: "cloud",
            settings_tab: "runtimes",
        },
        _ => CapabilityMeta {
            title: "Plugin",
            summary: "Studio capability",
            icon: "puzzle",
            settings_tab: "models",
        },
    }
}

fn system_disclosure(rows: &[&PluginRow]) -> UiNode {
    UiNode::Collapsible {
        id: "plugins-core-group".to_owned(),
        title: "System & Kernel".to_owned(),
        subtitle: Some("Protected core runtime, storage, tools & UI modules".to_owned()),
        trailing: Some(format!("{}", rows.len())),
        icon: Some("shield".to_owned()),
        tone: UiTone::Muted,
        default_open: false,
        children: vec![core_section(rows)],
    }
}

fn core_section(rows: &[&PluginRow]) -> UiNode {
    let mut items = Vec::new();
    for (idx, row) in rows.iter().enumerate() {
        if idx > 0 {
            items.push(UiNode::Divider);
        }
        items.push(core_row(row));
    }
    nodes::boxed(group_style(), items)
}

fn core_row(row: &PluginRow) -> UiNode {
    let info = nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(2),
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        vec![
            nodes::text(row.id.as_str(), TextSize::Xs, UiTone::Default),
            nodes::text(provides_label(row), TextSize::Xs, UiTone::Muted),
        ],
    );
    nodes::boxed(
        row_style(14, 9),
        vec![
            UiNode::StatusDot {
                tone: tone(row),
                size: Some(6),
            },
            info,
            nodes::badge("Core", UiTone::Muted),
        ],
    )
}

fn section_title(title: &str, subtitle: UiNode) -> UiNode {
    vertical(3, vec![nodes::bold(title, TextSize::Base, UiTone::Default), subtitle])
}

fn vertical(gap: u16, children: Vec<UiNode>) -> UiNode {
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(gap),
            ..NodeStyle::default()
        },
        children,
    )
}

fn group_style() -> NodeStyle {
    NodeStyle {
        axis: Axis::Vertical,
        radius: Some(12),
        bg: Some(SurfaceBg::Card),
        border: Some(BorderSide::All),
        ..NodeStyle::default()
    }
}

fn row_style(padding_x: u16, padding_y: u16) -> NodeStyle {
    NodeStyle {
        axis: Axis::Horizontal,
        align: Some(Align::Center),
        gap: Some(12),
        padding_x: Some(padding_x),
        padding_y: Some(padding_y),
        ..NodeStyle::default()
    }
}

fn card_row_style(radius: u16, padding_x: u16, padding_y: u16) -> NodeStyle {
    NodeStyle {
        axis: Axis::Horizontal,
        align: Some(Align::Center),
        gap: Some(10),
        padding_x: Some(padding_x),
        padding_y: Some(padding_y),
        radius: Some(radius),
        bg: Some(SurfaceBg::Card),
        border: Some(BorderSide::All),
        ..NodeStyle::default()
    }
}

fn icon_tile(name: &str) -> UiNode {
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            width: Some(32),
            height: Some(32),
            radius: Some(8),
            bg: Some(SurfaceBg::Hover),
            border: Some(BorderSide::All),
            align: Some(Align::Center),
            justify: Some(Justify::Center),
            ..NodeStyle::default()
        },
        vec![nodes::icon(name, 14, UiTone::Muted)],
    )
}

fn provides_label(row: &PluginRow) -> String {
    if row.provides.is_empty() {
        "no services".to_owned()
    } else {
        row.provides.join(" · ")
    }
}

fn tone(row: &PluginRow) -> UiTone {
    if is_failed(row) {
        UiTone::Danger
    } else if is_active(row) {
        UiTone::Success
    } else {
        UiTone::Muted
    }
}

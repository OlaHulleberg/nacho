use nacho_contracts::services;
use nacho_contracts::ui::{
    Align, Axis, BorderSide, ButtonVariant, Justify, NodeStyle, SurfaceBg, TextSize, UiNode, UiTone,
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
        header(studio, ext_count, status.plugins.len()),
        extensions_section(&user_wasm, &installed_catalog),
        capabilities_section(&capabilities),
        system_disclosure(&system),
    ];
    let inner = nodes::centered(820, 22, children);
    UiNode::Scroll {
        id: "plugins-scroll".to_owned(),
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

fn header(studio: &StudioState, extensions: usize, total: usize) -> UiNode {
    let mut left = Vec::new();
    if let Some(toggle) = nodes::rail_toggle(studio) {
        left.push(toggle);
    }
    let count = if extensions == 1 {
        "1 installed".to_owned()
    } else {
        format!("{extensions} installed")
    };
    left.push(nodes::bold("Plugins", TextSize::Xl, UiTone::Default));
    left.push(nodes::badge(
        count,
        if extensions > 0 {
            UiTone::Success
        } else {
            UiTone::Muted
        },
    ));
    let title = nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(4),
            ..NodeStyle::default()
        },
        vec![
            nodes::row(10, left),
            nodes::text(
                format!("Installed extensions, model providers, runtimes, and {total} kernel modules."),
                TextSize::Xs,
                UiTone::Muted,
            ),
        ],
    );
    let browse = Action::new("plugins-browse", "service.ui.shell", "set_view")
        .icon("store")
        .label("Browse Marketplace")
        .variant(ButtonVariant::Secondary)
        .payload(json!({ "view": "marketplace" }))
        .build();
    nodes::justify_row(10, Justify::Between, vec![title, browse])
}

fn extensions_section(wasm: &[&PluginRow], catalog: &[&CatalogItem]) -> UiNode {
    let subtitle = nodes::text(
        "WASM plugins, themes, and tools added from Marketplace",
        TextSize::Xs,
        UiTone::Muted,
    );
    let mut children = vec![section_title("Installed Extensions", subtitle)];
    if wasm.is_empty() && catalog.is_empty() {
        children.push(empty_extensions_card());
    } else {
        let mut cards: Vec<UiNode> = wasm.iter().map(|row| wasm_extension_card(row)).collect();
        cards.extend(catalog.iter().map(|item| catalog_extension_card(item)));
        children.push(UiNode::Grid {
            columns: 2,
            gap: 12,
            children: cards,
        });
    }
    vertical(10, children)
}

fn empty_extensions_card() -> UiNode {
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
    nodes::boxed(
        row_card_style(14, 16, 14),
        vec![icon_tile("puzzle"), copy, explore],
    )
}

fn wasm_extension_card(row: &PluginRow) -> UiNode {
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
                        size: Some(7),
                    },
                    nodes::bold(row.id.as_str(), TextSize::Sm, UiTone::Default),
                    nodes::badge("WASM", UiTone::Accent),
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
    nodes::boxed(row_card_style(12, 14, 12), vec![info, toggle])
}

fn catalog_extension_card(item: &CatalogItem) -> UiNode {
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
    nodes::boxed(
        row_card_style(12, 14, 12),
        vec![icon_tile(&item.icon), info, remove],
    )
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
        row_card_style(12, 14, 10),
        vec![icon_tile(meta.icon), info, configure],
    )
}

fn capability_meta(id: &str) -> CapabilityMeta {
    match id {
        "nacho.provider.anthropic" => CapabilityMeta {
            title: "Anthropic",
            summary: "Claude models via Anthropic API",
            icon: "sparkles",
            settings_tab: "models",
        },
        "nacho.provider.deepseek" => CapabilityMeta {
            title: "DeepSeek",
            summary: "DeepSeek V3 & reasoning models",
            icon: "sparkles",
            settings_tab: "models",
        },
        "nacho.provider.gemini" => CapabilityMeta {
            title: "Google Gemini",
            summary: "Gemini models via Google AI",
            icon: "sparkles",
            settings_tab: "models",
        },
        "nacho.provider.ollama" => CapabilityMeta {
            title: "Ollama",
            summary: "Local open-weight models",
            icon: "laptop",
            settings_tab: "models",
        },
        "nacho.provider.openai" => CapabilityMeta {
            title: "OpenAI",
            summary: "GPT & reasoning models",
            icon: "sparkles",
            settings_tab: "models",
        },
        "nacho.provider.openrouter" => CapabilityMeta {
            title: "OpenRouter",
            summary: "350+ models with one API key",
            icon: "sparkles",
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
    let children = rows.iter().map(|row| core_row(row)).collect();
    vertical(6, children)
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
    let style = NodeStyle {
        axis: Axis::Horizontal,
        align: Some(Align::Center),
        gap: Some(10),
        padding_x: Some(12),
        padding_y: Some(8),
        radius: Some(10),
        bg: Some(SurfaceBg::Panel),
        border: Some(BorderSide::All),
        ..NodeStyle::default()
    };
    nodes::boxed(
        style,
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
    vertical(2, vec![nodes::bold(title, TextSize::Sm, UiTone::Default), subtitle])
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

fn row_card_style(radius: u16, padding_x: u16, padding_y: u16) -> NodeStyle {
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
            bg: Some(SurfaceBg::AccentSoft),
            align: Some(Align::Center),
            justify: Some(Justify::Center),
            ..NodeStyle::default()
        },
        vec![nodes::icon(name, 15, UiTone::Accent)],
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

use nacho_contracts::marketplace::PluginPackage;
use nacho_contracts::services;
use nacho_contracts::ui::{
    Align, Axis, BorderSide, ButtonVariant, Justify, NodeStyle, SurfaceBg, TextSize, UiNode,
    UiTone, WindowRegion,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::host::Host;
use crate::manifest::{ID, SERVICE};
use crate::nodes::{self, Action};
use crate::state::StudioState;

const CATEGORIES: [&str; 4] = ["All", "WASM Plugins", "Themes", "Tools"];

#[derive(Debug, Clone, Default, Deserialize)]
struct CatalogItem {
    id: String,
    name: String,
    #[serde(default)]
    tagline: String,
    #[serde(default)]
    description: String,
    category: String,
    icon: String,
    author: String,
    version: String,
    #[serde(default)]
    featured: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct CatalogRes {
    #[serde(default)]
    items: Vec<CatalogItem>,
    #[serde(default)]
    installed_ids: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct LiveRegistryRes {
    #[serde(default)]
    registry_url: String,
    #[serde(default)]
    online: bool,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    packages: Vec<PluginPackage>,
    #[serde(default)]
    installed_ids: Vec<String>,
}

#[derive(Serialize)]
struct CatalogReq<'a> {
    query: &'a str,
    category: Option<&'a str>,
}

pub(crate) async fn page<H: Host>(host: &H, studio: &StudioState) -> UiNode {
    let catalog = load_catalog(host, studio).await;
    let live = load_live(host, studio).await;
    let mut children = vec![toolbar(studio)];
    if featured_visible(studio)
        && let Some(item) = featured(&catalog)
    {
        children.push(hero(item, installed(&catalog.installed_ids, &item.id)));
    }
    if show_wasm(studio) {
        children.push(wasm_section(&live));
    }
    if show_catalog(studio) {
        children.push(catalog_section(&catalog));
    }
    let scroll = UiNode::Scroll {
        id: "market-scroll".to_owned(),
        style: NodeStyle {
            axis: Axis::Vertical,
            flex_grow: Some(1),
            padding_x: Some(32),
            padding_y: Some(24),
            animation: Some(nodes::fade_in()),
            ..NodeStyle::default()
        },
        children: vec![nodes::centered(880, 20, children)],
    };
    nodes::stage(vec![top_bar(&live, studio.sidebar_open), scroll])
}

async fn load_catalog<H: Host>(host: &H, studio: &StudioState) -> CatalogRes {
    let category = match studio.market_category.as_str() {
        "All" | "WASM Plugins" => None,
        other => Some(other),
    };
    let request = CatalogReq {
        query: &studio.market_query,
        category,
    };
    host.call(services::MARKETPLACE, "catalog", encode(&request))
        .await
        .ok()
        .and_then(|value| serde_json::from_value(value).ok())
        .unwrap_or_default()
}

async fn load_live<H: Host>(host: &H, studio: &StudioState) -> LiveRegistryRes {
    host.call(
        services::MARKETPLACE,
        "live_registry",
        json!({ "query": studio.market_query }),
    )
    .await
    .ok()
    .and_then(|value| serde_json::from_value(value).ok())
    .unwrap_or_default()
}

fn encode(request: &CatalogReq<'_>) -> serde_json::Value {
    serde_json::to_value(request).unwrap_or(serde_json::Value::Null)
}

fn show_wasm(studio: &StudioState) -> bool {
    matches!(studio.market_category.as_str(), "All" | "WASM Plugins")
}

fn show_catalog(studio: &StudioState) -> bool {
    studio.market_category != "WASM Plugins"
}

fn featured_visible(studio: &StudioState) -> bool {
    studio.market_category == "All" && studio.market_query.trim().is_empty()
}

fn featured(catalog: &CatalogRes) -> Option<&CatalogItem> {
    catalog
        .items
        .iter()
        .find(|item| item.featured)
        .or_else(|| catalog.items.first())
}

fn installed(ids: &[String], id: &str) -> bool {
    ids.iter().any(|known| known == id)
}

fn top_bar(live: &LiveRegistryRes, sidebar_open: bool) -> UiNode {
    let status = if live.online {
        nodes::badge("Cloudflare Registry · Live", UiTone::Success)
    } else {
        nodes::badge("Registry Offline", UiTone::Warning)
    };
    let mut left_items = Vec::new();
    if !sidebar_open {
        left_items.push(UiNode::WindowControls);
    }
    left_items.push(nodes::bold("Marketplace", TextSize::Sm, UiTone::Default));
    left_items.push(status);
    let left = nodes::row(8, left_items);
    let refresh = Action::new("market-refresh", SERVICE, "refresh_marketplace")
        .icon("refresh-cw")
        .label("Refresh")
        .variant(ButtonVariant::Secondary)
        .build();
    let back = Action::new("market-back", "service.ui.shell", "set_view")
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
        vec![left, nodes::row(6, vec![refresh, back])],
    )
}

fn toolbar(studio: &StudioState) -> UiNode {
    let search_wrap = nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        vec![UiNode::TextInput {
            field_id: "market_search".to_owned(),
            placeholder: "Search WASM plugins, themes, tools...".to_owned(),
            value: studio.market_query.clone(),
            icon: Some("search".to_owned()),
            shortcut_hint: None,
            masked: false,
            service: SERVICE.to_owned(),
            plugin_id: ID.to_owned(),
            submit_action: Some("set_market_search".to_owned()),
        }],
    );
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            gap: Some(10),
            ..NodeStyle::default()
        },
        vec![search_wrap, pills(studio)],
    )
}

fn pills(studio: &StudioState) -> UiNode {
    let items = CATEGORIES
        .iter()
        .map(|category| pill(studio, category))
        .collect();
    nodes::row(4, items)
}

fn pill(studio: &StudioState, category: &str) -> UiNode {
    let active = studio.market_category == category;
    Action::new(
        &format!("market-pill-{category}"),
        SERVICE,
        "set_market_category",
    )
    .label(category)
    .variant(if active {
        ButtonVariant::Secondary
    } else {
        ButtonVariant::Ghost
    })
    .payload(json!({ "category": category }))
    .build()
}

fn wasm_section(live: &LiveRegistryRes) -> UiNode {
    let mut children = vec![nodes::justify_row(
        8,
        Justify::Between,
        vec![
            nodes::bold("Cloudflare WASM Registry", TextSize::Base, UiTone::Default),
            nodes::text(
                format!("{} packages", live.packages.len()),
                TextSize::Xs,
                UiTone::Muted,
            ),
        ],
    )];
    if let Some(error) = live.error.as_deref().filter(|_| !live.online) {
        children.push(UiNode::Card {
            title: Some("Registry unreachable".to_owned()),
            tone: UiTone::Warning,
            children: vec![nodes::text(error, TextSize::Xs, UiTone::Muted)],
        });
    } else if live.packages.is_empty() {
        children.push(UiNode::Card {
            title: Some("No WASM packages match".to_owned()),
            tone: UiTone::Muted,
            children: vec![nodes::text(
                "Publish a wasm32-wasip2 component or clear your search filter.",
                TextSize::Xs,
                UiTone::Muted,
            )],
        });
    } else {
        children.push(UiNode::Grid {
            columns: 2,
            gap: 12,
            children: live
                .packages
                .iter()
                .map(|pkg| wasm_card(pkg, installed(&live.installed_ids, &pkg.id)))
                .collect(),
        });
    }
    children.push(UiNode::Collapsible {
        id: "market-registry-config".to_owned(),
        title: "Custom Registry URL".to_owned(),
        subtitle: None,
        trailing: None,
        icon: Some("cloud".to_owned()),
        tone: UiTone::Muted,
        default_open: false,
        children: vec![registry_bar(live)],
    });
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(12),
            ..NodeStyle::default()
        },
        children,
    )
}

fn registry_bar(live: &LiveRegistryRes) -> UiNode {
    UiNode::TextInput {
        field_id: "market_registry_url".to_owned(),
        placeholder: "https://nacho-marketplace-cf.ola-hulleberg.workers.dev/index.json".to_owned(),
        value: live.registry_url.clone(),
        icon: Some("cloud".to_owned()),
        shortcut_hint: Some("Enter to switch".to_owned()),
        masked: false,
        service: services::MARKETPLACE.to_owned(),
        plugin_id: "nacho.marketplace".to_owned(),
        submit_action: Some("set_registry_url".to_owned()),
    }
}

fn wasm_card(pkg: &PluginPackage, is_installed: bool) -> UiNode {
    let head = nodes::row(
        10,
        vec![
            icon_tile("puzzle"),
            nodes::boxed(
                NodeStyle {
                    axis: Axis::Vertical,
                    gap: Some(2),
                    flex_grow: Some(1),
                    ..NodeStyle::default()
                },
                vec![
                    nodes::bold(pkg.id.as_str(), TextSize::Sm, UiTone::Default),
                    nodes::text(
                        format!("v{} · sha256:{}", pkg.version, short_sha(&pkg.sha256)),
                        TextSize::Xs,
                        UiTone::Muted,
                    ),
                ],
            ),
            nodes::badge("WASM", UiTone::Muted),
        ],
    );
    let provides = if pkg.provides.is_empty() {
        String::new()
    } else {
        format!("Provides: {}", pkg.provides.join(", "))
    };
    let foot = nodes::justify_row(
        8,
        Justify::Between,
        vec![
            status_label(is_installed),
            remote_install_button(&pkg.id, is_installed),
        ],
    );
    let mut body = vec![
        head,
        nodes::text(pkg.description.as_str(), TextSize::Xs, UiTone::Muted),
    ];
    if !provides.is_empty() {
        body.push(nodes::text(provides, TextSize::Xs, UiTone::Muted));
    }
    body.push(foot);
    nodes::boxed(card_style(12, 16, 14), body)
}

fn short_sha(sha: &str) -> &str {
    sha.get(..10).unwrap_or(sha)
}

fn remote_install_button(id: &str, is_installed: bool) -> UiNode {
    let (label, variant, action) = if is_installed {
        ("Uninstall", ButtonVariant::Ghost, "remove_remote")
    } else {
        ("Install", ButtonVariant::Secondary, "install_remote")
    };
    Action::new(
        &format!("market-{action}-{id}"),
        services::MARKETPLACE,
        action,
    )
    .label(label)
    .variant(variant)
    .plugin_id("nacho.marketplace")
    .payload(json!({ "id": id }))
    .build()
}

fn catalog_section(catalog: &CatalogRes) -> UiNode {
    let heading = nodes::justify_row(
        8,
        Justify::Between,
        vec![
            nodes::bold("Built-in Themes & Tools", TextSize::Base, UiTone::Default),
            nodes::text(
                format!("{} extensions", catalog.items.len()),
                TextSize::Xs,
                UiTone::Muted,
            ),
        ],
    );
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(12),
            ..NodeStyle::default()
        },
        vec![heading, grid(catalog)],
    )
}

fn grid(catalog: &CatalogRes) -> UiNode {
    if catalog.items.is_empty() {
        return UiNode::Card {
            title: Some("No matches".to_owned()),
            tone: UiTone::Muted,
            children: vec![nodes::text(
                "Try a different search or category.",
                TextSize::Sm,
                UiTone::Muted,
            )],
        };
    }
    UiNode::Grid {
        columns: 2,
        gap: 12,
        children: catalog
            .items
            .iter()
            .map(|item| card(item, installed(&catalog.installed_ids, &item.id)))
            .collect(),
    }
}

fn card(item: &CatalogItem, is_installed: bool) -> UiNode {
    let head = nodes::row(
        10,
        vec![
            icon_tile(&item.icon),
            nodes::boxed(
                NodeStyle {
                    axis: Axis::Vertical,
                    gap: Some(2),
                    flex_grow: Some(1),
                    ..NodeStyle::default()
                },
                vec![
                    nodes::bold(item.name.as_str(), TextSize::Sm, UiTone::Default),
                    nodes::text(
                        format!("{} · v{}", item.author, item.version),
                        TextSize::Xs,
                        UiTone::Muted,
                    ),
                ],
            ),
            nodes::badge(item.category.as_str(), UiTone::Muted),
        ],
    );
    let foot = nodes::justify_row(
        8,
        Justify::Between,
        vec![
            status_label(is_installed),
            install_button(&item.id, is_installed, "Install", "Remove"),
        ],
    );
    nodes::boxed(card_style(12, 16, 14), vec![head, description(item), foot])
}

fn description(item: &CatalogItem) -> UiNode {
    nodes::text(item.description.as_str(), TextSize::Xs, UiTone::Muted)
}

fn status_label(is_installed: bool) -> UiNode {
    if is_installed {
        nodes::badge("Installed", UiTone::Success)
    } else {
        nodes::text("Available", TextSize::Xs, UiTone::Muted)
    }
}

fn hero(item: &CatalogItem, is_installed: bool) -> UiNode {
    let badge = nodes::badge("FEATURED", UiTone::Accent);
    let title = nodes::row(
        10,
        vec![
            icon_tile(&item.icon),
            nodes::bold(item.name.as_str(), TextSize::Lg, UiTone::Default),
            badge,
        ],
    );
    let meta = nodes::text(
        format!("{} · v{} · {}", item.author, item.version, item.category),
        TextSize::Xs,
        UiTone::Muted,
    );
    let action = hero_install_button(&item.id, is_installed);
    let body = nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(6),
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        vec![
            title,
            nodes::bold(item.tagline.as_str(), TextSize::Sm, UiTone::Default),
            nodes::text(item.description.as_str(), TextSize::Xs, UiTone::Muted),
            meta,
        ],
    );
    let style = NodeStyle {
        axis: Axis::Horizontal,
        align: Some(Align::Center),
        justify: Some(Justify::Between),
        gap: Some(20),
        radius: Some(12),
        padding_x: Some(20),
        padding_y: Some(18),
        bg: Some(SurfaceBg::Card),
        border: Some(BorderSide::All),
        animation: Some(nodes::slide_up()),
        ..NodeStyle::default()
    };
    nodes::boxed(style, vec![body, action])
}

fn hero_install_button(id: &str, is_installed: bool) -> UiNode {
    let (label, variant, action) = if is_installed {
        ("Installed", ButtonVariant::Secondary, "remove_catalog")
    } else {
        ("Install", ButtonVariant::Primary, "install_catalog")
    };
    Action::new(
        &format!("market-hero-{action}-{id}"),
        services::MARKETPLACE,
        action,
    )
    .label(label)
    .variant(variant)
    .plugin_id("nacho.marketplace")
    .payload(json!({ "id": id }))
    .build()
}

fn install_button(id: &str, is_installed: bool, install: &str, remove: &str) -> UiNode {
    let (label, variant, action) = if is_installed {
        (remove, ButtonVariant::Ghost, "remove_catalog")
    } else {
        (install, ButtonVariant::Secondary, "install_catalog")
    };
    Action::new(
        &format!("market-{action}-{id}"),
        services::MARKETPLACE,
        action,
    )
    .label(label)
    .variant(variant)
    .plugin_id("nacho.marketplace")
    .payload(json!({ "id": id }))
    .build()
}

fn icon_tile(name: &str) -> UiNode {
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            width: Some(34),
            height: Some(34),
            radius: Some(8),
            bg: Some(SurfaceBg::Hover),
            border: Some(BorderSide::All),
            align: Some(Align::Center),
            justify: Some(Justify::Center),
            ..NodeStyle::default()
        },
        vec![nodes::icon(name, 15, UiTone::Default)],
    )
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

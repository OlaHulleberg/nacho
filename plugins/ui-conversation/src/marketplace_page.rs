use nacho_contracts::services;
use nacho_contracts::ui::{
    Align, Axis, BorderSide, ButtonVariant, Justify, NodeStyle, SurfaceBg, TextSize, UiNode, UiTone,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::host::Host;
use crate::manifest::{ID, SERVICE};
use crate::nodes::{self, Action};
use crate::state::StudioState;

const CATEGORIES: [&str; 5] = ["All", "Themes", "Tools", "Runtimes", "Workflows"];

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

#[derive(Serialize)]
struct CatalogReq<'a> {
    query: &'a str,
    category: Option<&'a str>,
}

pub(crate) async fn page<H: Host>(host: &H, studio: &StudioState) -> UiNode {
    let catalog = load(host, studio).await;
    let mut children = vec![header(), search(studio)];
    if featured_visible(studio)
        && let Some(item) = featured(&catalog)
    {
        children.push(hero(item, installed(&catalog, &item.id)));
    }
    children.push(pills(studio));
    children.push(grid(&catalog));
    UiNode::Scroll {
        id: "market-scroll".to_owned(),
        style: NodeStyle {
            axis: Axis::Vertical,
            flex_grow: Some(1),
            padding_x: Some(28),
            padding_y: Some(24),
            animation: Some(nodes::fade_in()),
            ..NodeStyle::default()
        },
        children: vec![nodes::centered(1040, 18, children)],
    }
}

async fn load<H: Host>(host: &H, studio: &StudioState) -> CatalogRes {
    let category = if studio.market_category == "All" {
        None
    } else {
        Some(studio.market_category.as_str())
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

fn encode(request: &CatalogReq<'_>) -> serde_json::Value {
    serde_json::to_value(request).unwrap_or(serde_json::Value::Null)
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

fn installed(catalog: &CatalogRes, id: &str) -> bool {
    catalog.installed_ids.iter().any(|known| known == id)
}

fn header() -> UiNode {
    let title = nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(2),
            ..NodeStyle::default()
        },
        vec![
            nodes::bold("Marketplace", TextSize::Xl, UiTone::Default),
            nodes::text(
                "Extend Nacho live — themes, tools, runtimes & workflows",
                TextSize::Xs,
                UiTone::Muted,
            ),
        ],
    );
    let refresh = Action::new("market-refresh", SERVICE, "refresh_marketplace")
        .icon("refresh-cw")
        .label("Refresh")
        .variant(ButtonVariant::Secondary)
        .build();
    nodes::justify_row(10, Justify::Between, vec![title, refresh])
}

fn search(studio: &StudioState) -> UiNode {
    UiNode::TextInput {
        field_id: "market_search".to_owned(),
        placeholder: "Search apps, themes, tools...".to_owned(),
        value: studio.market_query.clone(),
        icon: Some("search".to_owned()),
        shortcut_hint: None,
        masked: false,
        service: SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        submit_action: Some("set_market_search".to_owned()),
    }
}

fn pills(studio: &StudioState) -> UiNode {
    let items = CATEGORIES
        .iter()
        .map(|category| pill(studio, category))
        .collect();
    nodes::row(8, items)
}

fn pill(studio: &StudioState, category: &str) -> UiNode {
    let active = studio.market_category == category;
    Action::new(&format!("market-pill-{category}"), SERVICE, "set_market_category")
        .label(category)
        .variant(if active {
            ButtonVariant::Secondary
        } else {
            ButtonVariant::Ghost
        })
        .payload(json!({ "category": category }))
        .build()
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
        gap: 14,
        children: catalog
            .items
            .iter()
            .map(|item| card(item, installed(catalog, &item.id)))
            .collect(),
    }
}

fn card(item: &CatalogItem, installed: bool) -> UiNode {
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
            nodes::badge(item.category.as_str(), UiTone::Accent),
        ],
    );
    let foot = nodes::justify_row(
        8,
        Justify::Between,
        vec![
            status_label(installed),
            install_button(&item.id, installed, "Install", "Remove"),
        ],
    );
    nodes::boxed(card_style(14, 18, 16), vec![head, description(item), foot])
}

fn description(item: &CatalogItem) -> UiNode {
    nodes::text(item.description.as_str(), TextSize::Xs, UiTone::Muted)
}

fn status_label(installed: bool) -> UiNode {
    if installed {
        nodes::badge("Installed", UiTone::Success)
    } else {
        nodes::text("Available", TextSize::Xs, UiTone::Muted)
    }
}

fn hero(item: &CatalogItem, installed: bool) -> UiNode {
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
    let action = install_button(&item.id, installed, "Install", "Installed · Remove");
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
    let mut style = card_style(16, 24, 20);
    style.animation = Some(nodes::slide_up());
    nodes::boxed(style, vec![body, action])
}

fn install_button(id: &str, installed: bool, install: &str, remove: &str) -> UiNode {
    let (label, variant, action) = if installed {
        (remove, ButtonVariant::Secondary, "remove_catalog")
    } else {
        (install, ButtonVariant::Primary, "install_catalog")
    };
    Action::new(&format!("market-{action}-{id}"), services::MARKETPLACE, action)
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
            width: Some(36),
            height: Some(36),
            radius: Some(10),
            bg: Some(SurfaceBg::AccentSoft),
            align: Some(Align::Center),
            justify: Some(Justify::Center),
            ..NodeStyle::default()
        },
        vec![nodes::icon(name, 18, UiTone::Accent)],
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
use super::*;
use crate::art;
use std::collections::{BTreeMap, BTreeSet};

fn family(item: &CatalogItemView) -> String {
    let families: Vec<_> = item
        .provides
        .iter()
        .filter_map(|s| s.strip_prefix("service.")?.split_once('.').map(|v| v.0))
        .filter(|part| !part.is_empty())
        .collect();
    for key in &families {
        if let Some(registry) = item
            .requires
            .iter()
            .find(|s| **s == format!("service.{key}s") || **s == format!("service.{key}"))
        {
            return registry.trim_start_matches("service.").to_lowercase();
        }
    }
    families
        .first()
        .copied()
        .unwrap_or(item.category.trim())
        .to_lowercase()
}

pub(super) fn prepare(items: &mut [CatalogItemView]) {
    let mut members = BTreeMap::<String, BTreeSet<String>>::new();
    let mut names = BTreeMap::<String, BTreeSet<String>>::new();
    for item in items.iter_mut() {
        item.category = family(item);
        members
            .entry(item.category.clone())
            .or_default()
            .insert(item.id.clone());
        names
            .entry(name(item).to_lowercase())
            .or_default()
            .insert(item.id.clone());
    }
    for item in items {
        if item.category.is_empty() || members[&item.category].len() < 2 {
            item.category = "other".into();
        }
        if names[&name(item).to_lowercase()].len() > 1 {
            item.display_name = Some(title(item.id.strip_prefix("nacho.").unwrap_or(&item.id)));
        }
    }
}

pub(crate) fn title(raw: &str) -> String {
    raw.split(['.', '_', '-', ' '])
        .filter(|s| !s.is_empty())
        .map(|part| {
            if matches!(
                part.to_ascii_lowercase().as_str(),
                "ui" | "acp" | "rpc" | "llm"
            ) {
                return part.to_ascii_uppercase();
            }
            let mut chars = part.chars();
            chars.next().map_or_else(String::new, |ch| {
                format!("{}{tail}", ch.to_uppercase(), tail = chars.as_str())
            })
        })
        .collect::<Vec<_>>()
        .join(" ")
}

pub(crate) fn name(item: &CatalogItemView) -> String {
    if let Some(display) = &item.display_name {
        return display.clone();
    }
    let raw = item.name.trim();
    if raw.is_empty() {
        return title(item.id.strip_prefix("nacho.").unwrap_or(&item.id));
    }
    if let Some((prefix, rest)) = raw.split_once(' ')
        && rest != "Registry"
        && item
            .provides
            .iter()
            .any(|s| s.starts_with(&format!("service.{}.", prefix.to_lowercase())))
    {
        return rest.to_owned();
    }
    raw.to_owned()
}

fn matching(item: &CatalogItemView, query: &str) -> bool {
    if name(item).to_lowercase().contains(query) {
        return true;
    }
    let values = [
        &item.id,
        &item.name,
        &item.summary,
        &item.category,
        &item.repo_name,
    ];
    values
        .into_iter()
        .chain(item.provides.iter())
        .chain(item.requires.iter())
        .any(|s| s.to_lowercase().contains(query))
}

pub(crate) fn browse(view: &PluginsViewState, state: &ReposState, night: bool) -> Vec<UiNode> {
    let query = view.query.trim().to_lowercase();
    let mut rows = vec![sync::status(state)];
    if state.catalog.is_empty() {
        rows.insert(
            0,
            art::display(
                match view.tab.as_str() {
                    "collections" => "Collections",
                    "all" => "All plugins",
                    _ => "Discover",
                },
                28,
                false,
                None,
            ),
        );
        return rows;
    }
    if query.is_empty() && view.tab == "collections" && view.collection.is_none() {
        rows.extend(collections::gallery(state, night));
        return rows;
    }
    if query.is_empty() && view.tab == "discover" {
        rows.push(collections::hero(view.slide, night, false));
        rows.extend(picks(view, state));
    }
    if let Some(scene) = view.collection {
        rows.push(collections::hero(scene, night, true));
    }
    let items: Vec<_> = state
        .catalog
        .iter()
        .filter(|item| {
            (view.tab != "all" || view.category == "all" || view.category == item.category)
                && view
                    .collection
                    .is_none_or(|scene| collections::includes(scene, item))
                && matching(item, &query)
        })
        .collect();
    let heading = catalog_heading(view, &query);
    rows.push(nodes::row(
        9,
        vec![
            art::display(&heading, 28, false, None),
            nodes::badge(items.len().to_string(), UiTone::Muted),
        ],
    ));
    if view.collection.is_none()
        && let Some(chips) = navigation::category_chips(view, state)
    {
        rows.push(chips);
    }
    rows.push(if items.is_empty() {
        empty_box("No matching plugins. Try another search or category.")
    } else {
        grid(items, "catalog")
    });
    rows
}

fn catalog_heading(view: &PluginsViewState, query: &str) -> String {
    if !query.is_empty() {
        "Search results".into()
    } else if view.category != "all" {
        title(&view.category)
    } else if view.collection.is_some() {
        "In this collection".into()
    } else {
        "All plugins".into()
    }
}

fn picks(view: &PluginsViewState, state: &ReposState) -> Vec<UiNode> {
    let mut sorted: Vec<_> = state
        .catalog
        .iter()
        .filter(|item| item.status != "incompatible")
        .collect();
    sorted.sort_by_key(|item| std::cmp::Reverse(item.requires.len()));
    let mut seen = BTreeSet::new();
    let mut first = Vec::new();
    sorted.retain(|item| {
        if !item.summary.is_empty() && seen.insert(&item.category) {
            first.push(*item);
            false
        } else {
            true
        }
    });
    first.extend(sorted);
    let count = first.len();
    if count <= 1 {
        return vec![];
    }
    let start = view.picks % count;
    first.rotate_left(start);
    first.truncate(3);
    let mut heading = vec![art::display("Editor’s picks", 28, false, None)];
    if count > 3 {
        heading.push(nodes::row(
            6,
            vec![
                collections::arrow(
                    "picks-prev",
                    false,
                    json!({"picks": (start + count - 1) % count}),
                ),
                collections::arrow("picks-next", true, json!({"picks": (start + 1) % count})),
            ],
        ));
    }
    vec![
        nodes::justify_row(12, Justify::Between, heading),
        grid(first, "pick"),
    ]
}

fn grid(items: Vec<&CatalogItemView>, prefix: &str) -> UiNode {
    UiNode::Grid {
        columns: 3,
        gap: 14,
        children: items.into_iter().map(|item| card(item, prefix)).collect(),
    }
}

pub(crate) fn tile(item: &CatalogItemView) -> UiNode {
    if let Some(icon) = item
        .icon
        .as_deref()
        .map(str::trim)
        .filter(|s| s.starts_with("<svg"))
    {
        return icon_tile(icon, 48);
    }
    let colors = [
        "#563D87", "#22545A", "#A44730", "#28446B", "#834920", "#362F45",
    ];
    let key = item.id.bytes().fold(0usize, |acc, b| {
        acc.wrapping_mul(31).wrapping_add(usize::from(b))
    });
    let bg = colors[key % colors.len()];
    colored_icon_tile(
        item.icon
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| service_symbol(item)),
        bg,
        bg,
        "#FFF7E9",
        48,
    )
}

pub(crate) fn icon_tile(icon: &str, size: u16) -> UiNode {
    let svg = icon.trim().starts_with("<svg");
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            width: Some(size),
            height: Some(size),
            radius: Some(size * 27 / 100),
            bg: Some(SurfaceBg::Hover),
            border: Some(BorderSide::All),
            align: Some(Align::Center),
            justify: Some(Justify::Center),
            ..NodeStyle::default()
        },
        vec![UiNode::Icon {
            name: icon.trim().to_owned(),
            size: Some(if svg { size * 2 / 3 } else { 14 }),
            tone: if svg { UiTone::Default } else { UiTone::Muted },
            color: None,
        }],
    )
}

fn service_symbol(item: &CatalogItemView) -> &'static str {
    for contract in &item.provides {
        let icon = match contract.split('.').nth(1) {
            Some("ui") => "panel-left",
            Some("accounts") => "user",
            Some("workspace" | "projects") => "folder",
            Some("runtime" | "runtimes") => "terminal",
            Some("provider" | "providers") => "sparkles",
            Some("tools") => "wrench",
            Some("swarm" | "orchestration") => "users",
            Some("loop") => "refresh-cw",
            _ => continue,
        };
        return icon;
    }
    "puzzle"
}

fn card_heading(item: &CatalogItemView) -> UiNode {
    let installed = item.installed_version.is_some() || item.status == "installed";
    let mut badges = Vec::new();
    if installed {
        badges.push(nodes::badge("Installed", UiTone::Success));
    }
    match item.status.as_str() {
        "update_available" => badges.push(nodes::badge("Update", UiTone::Accent)),
        "incompatible" => badges.push(nodes::badge("Incompatible", UiTone::Warning)),
        _ if !installed => badges.push(nodes::badge("Available", UiTone::Muted)),
        _ => {}
    }
    nodes::justify_row(
        8,
        Justify::Between,
        vec![
            tile(item),
            nodes::boxed(
                NodeStyle {
                    gap: Some(4),
                    align: Some(Align::End),
                    ..Default::default()
                },
                badges,
            ),
        ],
    )
}

fn card(item: &CatalogItemView, prefix: &str) -> UiNode {
    UiNode::Clickable {
        id: format!("{prefix}-{}", item.id),
        active: false,
        style: NodeStyle {
            height: Some(196),
            overflow: Some(nacho_contracts::ui::OverflowMode::Hidden),
            gap: Some(8),
            padding_x: Some(16),
            padding_y: Some(16),
            radius: Some(15),
            ..group_style()
        },
        service: SERVICE.into(),
        plugin_id: ID.into(),
        action_id: "browse_plugins".into(),
        payload: json!({"detail": item.id}),
        context_menu: vec![],
        children: vec![
            card_heading(item),
            card_title(name(item)),
            nodes::boxed(
                NodeStyle {
                    height: Some(36),
                    overflow: Some(nacho_contracts::ui::OverflowMode::Hidden),
                    ..Default::default()
                },
                vec![nodes::text(purpose(item), TextSize::Sm, UiTone::Muted)],
            ),
            UiNode::Spacer,
            nodes::row(
                6,
                vec![
                    nodes::icon("puzzle", 14, UiTone::Muted),
                    nodes::text(
                        format!("{} · v{}", title(&item.category), item.version),
                        TextSize::Xs,
                        UiTone::Muted,
                    ),
                ],
            ),
        ],
    }
}

fn card_title(value: String) -> UiNode {
    UiNode::RichText {
        value,
        size: TextSize::Base,
        tone: UiTone::Default,
        bold: true,
        mono: false,
        truncate: true,
        color: None,
        size_px: None,
        weight: None,
    }
}

pub(crate) fn purpose(item: &CatalogItemView) -> String {
    if !item.summary.trim().is_empty() {
        return item
            .summary
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
    }
    if let Some(service) = item.provides.first() {
        let name = title(service.trim_start_matches("service."));
        return format!("Provides {name} for the workspace.");
    }
    "No description provided.".into()
}

pub(crate) fn updates(state: &ReposState) -> Vec<UiNode> {
    let mut heading = vec![art::display("Updates", 34, false, None)];
    let mut rows = Vec::new();
    for item in state
        .catalog
        .iter()
        .filter(|item| item.status == "update_available")
    {
        let note = update_note(item);
        let copy = nodes::boxed(
            NodeStyle {
                flex_grow: Some(1),
                gap: Some(4),
                ..Default::default()
            },
            vec![
                nodes::bold(name(item), TextSize::Base, UiTone::Default),
                nodes::text(note, TextSize::Sm, UiTone::Muted),
            ],
        );
        let updating = state.updating_plugins.iter().any(|id| id == &item.id);
        rows.push(nodes::boxed(
            NodeStyle {
                border: Some(BorderSide::Bottom),
                ..row_style(12, 14)
            },
            vec![tile(item), copy, catalog_action(item, updating)],
        ));
    }
    if rows.is_empty() {
        if sync::health(state) == sync::Health::Verified && !state.catalog.is_empty() {
            rows.push(empty_box("No updates found in the verified catalog."));
        }
    } else {
        let updating_any = !state.updating_plugins.is_empty();
        heading.push(
            Action::new("repos-update-all", SERVICE, "update_all_plugins")
                .icon("download")
                .label("Update all")
                .variant(ButtonVariant::Primary)
                .loading(updating_any)
                .build(),
        );
    }
    rows.insert(0, sync::status(state));
    rows.insert(0, nodes::justify_row(8, Justify::Between, heading));
    if state.updates_settings {
        rows.insert(1, updates_link());
    }
    rows
}

fn update_note(item: &CatalogItemView) -> String {
    match &item.installed_version {
        Some(version) if *version == item.version => {
            format!("Rebuilt package · v{version} · Checksum changed")
        }
        Some(version) => format!("v{version} → v{}", item.version),
        None => format!("New version · v{}", item.version),
    }
}

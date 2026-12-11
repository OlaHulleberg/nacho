use super::*;
use std::collections::BTreeSet;

pub(crate) fn rail(
    view: &PluginsViewState,
    repos: Option<&ReposState>,
    installed: usize,
    active: usize,
) -> UiNode {
    let rows = sections(view, repos, installed);
    let scroll = UiNode::Scroll {
        id: "plugin-sections".into(),
        style: NodeStyle {
            flex_grow: Some(1),
            gap: Some(4),
            ..Default::default()
        },
        mode: Default::default(),
        on_near_start: None,
        on_near_end: None,
        children: rows,
    };
    nodes::boxed(
        NodeStyle {
            width: Some(226),
            full_height: true,
            padding_x: Some(14),
            padding_y: Some(18),
            gap: Some(14),
            bg: Some(SurfaceBg::Panel),
            border: Some(BorderSide::Right),
            ..Default::default()
        },
        vec![
            nodes::row(
                9,
                vec![
                    nodes::avatar(26),
                    nodes::bold("Nacho", TextSize::Base, UiTone::Default),
                ],
            ),
            scroll,
            tab_item("local", "Load local WASM", "upload", None, view),
            UiNode::Divider,
            nodes::row(
                7,
                vec![
                    UiNode::StatusDot {
                        tone: if active == installed {
                            UiTone::Success
                        } else {
                            UiTone::Warning
                        },
                        size: Some(7),
                    },
                    nodes::text(
                        format!("{active} / {installed} active"),
                        TextSize::Xs,
                        UiTone::Muted,
                    ),
                ],
            ),
        ],
    )
}

fn tab_item(tab: &str, title: &str, icon: &str, count: Option<usize>, view: &PluginsViewState) -> UiNode {
    UiNode::ListItem {
        id: format!("plugins-tab-{tab}"),
        icon: Some(icon.into()),
        title: title.into(),
        subtitle: None,
        trailing: None,
        badge: count.filter(|n| *n > 0).map(|n| n.to_string()),
        active: view.tab == tab && view.category == "all",
        service: SERVICE.into(),
        plugin_id: ID.into(),
        action_id: "set_plugin_tab".into(),
        payload: json!({"tab": tab}),
    }
}

fn categories(view: &PluginsViewState, state: &ReposState) -> Vec<UiNode> {
    let groups = state
        .catalog
        .iter()
        .map(|item| &item.category)
        .collect::<BTreeSet<_>>();
    if groups.is_empty() {
        return Vec::new();
    }
    let mut rows = vec![
        UiNode::Divider,
        nodes::text("CATEGORIES", TextSize::Xs, UiTone::Muted),
    ];
    rows.extend(groups.into_iter().map(|category| UiNode::ListItem {
        id: format!("plugins-category-{category}"),
        icon: Some("puzzle".into()),
        title: catalog::title(category),
        subtitle: None,
        trailing: None,
        badge: None,
        active: view.tab == "all" && view.category == *category,
        service: SERVICE.into(),
        plugin_id: ID.into(),
        action_id: "set_plugin_category".into(),
        payload: json!({"category": category}),
    }));
    rows
}

pub(crate) fn search(view: &PluginsViewState) -> UiNode {
    nodes::boxed(
        NodeStyle {
            change_action: Some("set_plugin_search".into()),
            flex_grow: Some(1),
            max_width: Some(556),
            ..Default::default()
        },
        vec![UiNode::TextInput {
            field_id: "plugins_search".into(),
            placeholder: "Search plugins…".into(),
            value: view.query.clone(),
            icon: Some("search".into()),
            shortcut_hint: None,
            masked: false,
            service: SERVICE.into(),
            plugin_id: ID.into(),
            submit_action: Some("set_plugin_search".into()),
        }],
    )
}

fn sections(view: &PluginsViewState, repos: Option<&ReposState>, installed: usize) -> Vec<UiNode> {
    let mut rows = vec![nodes::text("PLUGINS", TextSize::Xs, UiTone::Muted)];
    if repos.is_some() {
        for (tab, title, icon) in [
            ("discover", "Discover", "compass"),
            ("collections", "Collections", "layers"),
            ("all", "All plugins", "layout-grid"),
        ] {
            rows.push(tab_item(tab, title, icon, None, view));
        }
    }
    rows.push(tab_item("installed", "Installed", "box", Some(installed), view));
    if let Some(state) = repos {
        rows.push(tab_item(
            "updates",
            "Updates",
            "download",
            Some(state.updates_available),
            view,
        ));
        rows.push(tab_item("repos", "Repositories", "globe", None, view));
        rows.extend(categories(view, state));
    }
    rows
}

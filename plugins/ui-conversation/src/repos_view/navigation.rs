use super::*;
use std::collections::BTreeSet;

pub(crate) fn tab_bar(
    view: &PluginsViewState,
    repos: Option<&ReposState>,
    installed: usize,
) -> UiNode {
    let mut tabs = Vec::new();
    if repos.is_some() {
        for (tab, label, icon) in [
            ("discover", "Discover", "compass"),
            ("collections", "Collections", "layers"),
            ("all", "All plugins", "layout-grid"),
        ] {
            tabs.push(tab_button(tab, label, icon, None, view));
        }
    }
    let installed_label = if installed > 0 {
        format!("Installed · {installed}")
    } else {
        "Installed".to_owned()
    };
    tabs.push(tab_button("installed", &installed_label, "box", None, view));
    if let Some(state) = repos {
        tabs.push(tab_button(
            "updates",
            "Updates",
            "download",
            Some(state.updates_available),
            view,
        ));
        tabs.push(tab_button("repos", "Repositories", "globe", None, view));
    }
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            padding_x: Some(12),
            padding_y: Some(8),
            align: Some(Align::Center),
            ..Default::default()
        },
        vec![nodes::segments("plugins-tabs", nodes::row(2, tabs))],
    )
}

pub(crate) fn breadcrumb(view: &PluginsViewState) -> Option<UiNode> {
    if view.tab != "all" || view.category == "all" {
        return None;
    }
    Some(nodes::row(
        4,
        vec![
            Action::new("plugins-crumb-scope", SERVICE, "set_plugin_tab")
                .label("All categories")
                .icon("arrow-left")
                .variant(ButtonVariant::Ghost)
                .payload(json!({"tab":"all"}))
                .build(),
        ],
    ))
}

fn tab_button(
    tab: &str,
    label: &str,
    icon: &str,
    badge: Option<usize>,
    view: &PluginsViewState,
) -> UiNode {
    let active = view.tab == tab;
    let button = Action::new(&format!("plugins-tab-{tab}"), SERVICE, "set_plugin_tab")
        .icon(icon)
        .label(label)
        .variant(if active {
            ButtonVariant::Secondary
        } else {
            ButtonVariant::Ghost
        })
        .payload(json!({ "tab": tab }))
        .build();
    match badge.filter(|count| *count > 0) {
        Some(count) => nodes::row(
            4,
            vec![button, nodes::badge(count.to_string(), UiTone::Accent)],
        ),
        None => button,
    }
}

pub(super) fn category_chips(view: &PluginsViewState, state: &ReposState) -> Option<UiNode> {
    let groups = state
        .catalog
        .iter()
        .map(|item| item.category.as_str())
        .collect::<BTreeSet<_>>();
    if groups.is_empty() {
        return None;
    }
    let mut chips = vec![category_chip("all", "All", view.category == "all")];
    chips.extend(groups.into_iter().map(|category| {
        category_chip(
            category,
            &catalog::title(category),
            view.category == category,
        )
    }));
    Some(nodes::segments("plugins-categories", nodes::row(6, chips)))
}

fn category_chip(category: &str, label: &str, active: bool) -> UiNode {
    Action::new(
        &format!("plugins-category-{category}"),
        SERVICE,
        "set_plugin_category",
    )
    .label(label)
    .variant(if active {
        ButtonVariant::Secondary
    } else {
        ButtonVariant::Ghost
    })
    .payload(json!({ "category": category }))
    .build()
}

pub(crate) fn search(view: &PluginsViewState) -> UiNode {
    nodes::boxed(
        NodeStyle {
            change_action: Some("set_plugin_search".into()),
            padding_x: Some(24),
            padding_y: Some(8),
            ..Default::default()
        },
        vec![UiNode::TextInput {
            field_id: "plugins_search".into(),
            placeholder: "Search plugins...".into(),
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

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
            padding_x: Some(20),
            padding_y: Some(8),
            border: Some(BorderSide::Bottom),
            align: Some(Align::Center),
            ..Default::default()
        },
        vec![nodes::row(6, tabs)],
    )
}

pub(crate) fn breadcrumb(view: &PluginsViewState, detail_name: Option<&str>) -> Option<UiNode> {
    let has_collection = view.collection.is_some();
    let has_category = view.tab == "all" && view.category != "all";
    if detail_name.is_none() && !has_collection && !has_category {
        return None;
    }
    let root_tab = if has_collection {
        "collections"
    } else {
        view.tab.as_str()
    };
    let mut parts = vec![crumb_link(
        "plugins-crumb-root",
        tab_label(root_tab),
        Some("arrow-left"),
        "set_plugin_tab",
        json!({ "tab": root_tab }),
    )];
    append_scope_crumb(view, detail_name.is_some(), &mut parts);
    if let Some(name) = detail_name {
        parts.push(crumb_sep());
        parts.push(nodes::bold(name, TextSize::Sm, UiTone::Default));
    }
    Some(nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            padding_x: Some(20),
            padding_y: Some(6),
            border: Some(BorderSide::Bottom),
            align: Some(Align::Center),
            ..Default::default()
        },
        vec![nodes::row(4, parts)],
    ))
}

fn append_scope_crumb(view: &PluginsViewState, has_detail: bool, parts: &mut Vec<UiNode>) {
    if let Some(scene) = view.collection {
        let name = collections::guide_name(scene);
        parts.push(crumb_sep());
        parts.push(if has_detail {
            crumb_link(
                "plugins-crumb-collection",
                &name,
                None,
                "browse_plugins",
                json!({ "collection": scene }),
            )
        } else {
            nodes::bold(name, TextSize::Sm, UiTone::Default)
        });
    } else if view.tab == "all" && view.category != "all" {
        let cat_label = catalog::title(&view.category);
        parts.push(crumb_sep());
        parts.push(if has_detail {
            crumb_link(
                "plugins-crumb-category",
                &cat_label,
                None,
                "set_plugin_category",
                json!({ "category": &view.category }),
            )
        } else {
            nodes::bold(cat_label, TextSize::Sm, UiTone::Default)
        });
    }
}

fn crumb_link(
    id: &str,
    label: &str,
    icon: Option<&str>,
    action: &str,
    payload: Value,
) -> UiNode {
    let mut builder = Action::new(id, SERVICE, action)
        .label(label)
        .variant(ButtonVariant::Ghost)
        .payload(payload);
    if let Some(name) = icon {
        builder = builder.icon(name);
    }
    builder.build()
}

fn crumb_sep() -> UiNode {
    nodes::text("/", TextSize::Sm, UiTone::Muted)
}

fn tab_label(tab: &str) -> &'static str {
    match tab {
        "discover" => "Discover",
        "collections" => "Collections",
        "all" => "All plugins",
        "installed" => "Installed",
        "updates" => "Updates",
        "repos" => "Repositories",
        "local" => "Load local WASM",
        _ => "Customize",
    }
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
    Some(nodes::row(6, chips))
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
            flex_grow: Some(1),
            max_width: Some(420),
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

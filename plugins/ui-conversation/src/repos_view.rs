use nacho_contracts::services;
use nacho_contracts::ui::{
    Align, Axis, BorderSide, ButtonVariant, Justify, NodeStyle, SurfaceBg, TextSize, UiNode,
    UiTone,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::host::Host;
use crate::manifest::{ID, SERVICE};
use crate::nodes::{self, Action};
use crate::state::PluginsViewState;

#[derive(Debug, Clone, Default, Deserialize)]
pub(crate) struct ReposState {
    #[serde(default)]
    pub sources: Vec<RepoSourceView>,
    #[serde(default)]
    pub catalog: Vec<CatalogItemView>,
    #[serde(default)]
    pub auto_update: bool,
    #[serde(default)]
    pub contracts_version: String,
    #[serde(default)]
    pub updates_available: usize,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub(crate) struct RepoSourceView {
    pub id: String,
    pub name: String,
    pub url: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub fingerprint: String,
    #[serde(default)]
    pub last_error: Option<String>,
    #[serde(default)]
    pub plugin_count: usize,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub(crate) struct CatalogItemView {
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub min_contracts_version: String,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default)]
    pub repo_id: String,
    #[serde(default)]
    pub repo_name: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub persisted_wasm: bool,
}

pub(crate) async fn load<H: Host>(host: &H) -> Option<ReposState> {
    host.call(services::PLUGIN_REPOS, "get_state", Value::Null)
        .await
        .ok()
        .and_then(|value| serde_json::from_value(value).ok())
}

pub(crate) fn tabs_bar(
    view: &PluginsViewState,
    installed_count: usize,
    repos: &ReposState,
) -> UiNode {
    let tab = active_tab(view);
    let browse_label = if repos.updates_available > 0 {
        format!("Browse ({} · {} updates)", repos.catalog.len(), repos.updates_available)
    } else {
        format!("Browse ({})", repos.catalog.len())
    };
    let left = nodes::row(
        6,
        vec![
            tab_button("installed", &format!("Installed ({installed_count})"), "puzzle", tab),
            tab_button("browse", &browse_label, "package", tab),
            tab_button(
                "repos",
                &format!("Repositories ({})", repos.sources.len()),
                "globe",
                tab,
            ),
        ],
    );
    let mut right = vec![
        Action::new("repos-refresh-all", SERVICE, "refresh_plugin_repos")
            .icon("refresh-cw")
            .label("Sync")
            .variant(ButtonVariant::Secondary)
            .build(),
    ];
    if repos.updates_available > 0 {
        right.push(
            Action::new("repos-update-all", SERVICE, "update_all_plugins")
                .icon("download")
                .label(&format!("Update all ({})", repos.updates_available))
                .variant(ButtonVariant::Primary)
                .build(),
        );
    }
    nodes::justify_row(10, Justify::Between, vec![left, nodes::row(8, right)])
}

pub(crate) fn active_tab(view: &PluginsViewState) -> &str {
    match view.tab.as_str() {
        "browse" => "browse",
        "repos" => "repos",
        _ => "installed",
    }
}

pub(crate) fn browse_section(view: &PluginsViewState, repos: &ReposState) -> Vec<UiNode> {
    let items: Vec<&CatalogItemView> = repos
        .catalog
        .iter()
        .filter(|item| matches_browse(item, view))
        .collect();
    let list = if repos.catalog.is_empty() {
        empty_catalog_card()
    } else if items.is_empty() {
        empty_box("No plugins match the current search or category.")
    } else {
        catalog_list(&items)
    };
    vec![browse_toolbar(view, repos), list]
}

pub(crate) fn repos_section(repos: &ReposState) -> Vec<UiNode> {
    vec![
        auto_update_card(repos),
        add_repo_card(),
        sources_card(&repos.sources),
    ]
}

fn tab_button(id: &str, label: &str, icon: &str, current: &str) -> UiNode {
    Action::new(&format!("plugins-tab-{id}"), SERVICE, "set_plugin_tab")
        .icon(icon)
        .label(label)
        .variant(if current == id {
            ButtonVariant::Secondary
        } else {
            ButtonVariant::Ghost
        })
        .payload(json!({ "tab": id }))
        .build()
}

fn browse_toolbar(view: &PluginsViewState, repos: &ReposState) -> UiNode {
    let search = nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        vec![UiNode::TextInput {
            field_id: "plugins_search".to_owned(),
            placeholder: "Search repositories for plugins...".to_owned(),
            value: view.query.clone(),
            icon: Some("search".to_owned()),
            shortcut_hint: None,
            masked: false,
            service: SERVICE.to_owned(),
            plugin_id: ID.to_owned(),
            submit_action: Some("set_plugin_search".to_owned()),
        }],
    );
    let categories = ["all", "providers", "runtimes", "ui", "tools", "core"];
    let pills: Vec<UiNode> = categories
        .iter()
        .map(|cat| category_button(cat, &view.category))
        .collect();
    let host_badge = nodes::badge(
        format!("Host API v{}", repos.contracts_version),
        UiTone::Muted,
    );
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(10),
            ..NodeStyle::default()
        },
        vec![
            nodes::justify_row(10, Justify::Between, vec![search, host_badge]),
            nodes::row(6, pills),
        ],
    )
}

fn category_button(cat: &str, current: &str) -> UiNode {
    let active = current == cat || (cat == "all" && current.is_empty());
    let label = match cat {
        "providers" => "Providers",
        "runtimes" => "Runtimes",
        "ui" => "UI",
        "tools" => "Tools",
        "core" => "Core",
        _ => "All",
    };
    Action::new(&format!("plugins-cat-{cat}"), SERVICE, "set_plugin_category")
        .label(label)
        .variant(if active {
            ButtonVariant::Secondary
        } else {
            ButtonVariant::Ghost
        })
        .payload(json!({ "category": cat }))
        .build()
}

fn matches_browse(item: &CatalogItemView, view: &PluginsViewState) -> bool {
    let cat = view.category.trim();
    if !cat.is_empty() && cat != "all" && item.category != cat {
        return false;
    }
    let query = view.query.trim().to_ascii_lowercase();
    if query.is_empty() {
        return true;
    }
    item.id.to_ascii_lowercase().contains(&query)
        || item.name.to_ascii_lowercase().contains(&query)
        || item.summary.to_ascii_lowercase().contains(&query)
        || item.repo_name.to_ascii_lowercase().contains(&query)
}

fn empty_catalog_card() -> UiNode {
    let sync = Action::new("repos-sync-empty", SERVICE, "refresh_plugin_repos")
        .icon("refresh-cw")
        .label("Sync repositories now")
        .variant(ButtonVariant::Primary)
        .build();
    nodes::boxed(
        group_style(),
        vec![nodes::boxed(
            NodeStyle {
                axis: Axis::Horizontal,
                align: Some(Align::Center),
                justify: Some(Justify::Between),
                padding_x: Some(16),
                padding_y: Some(16),
                gap: Some(12),
                ..NodeStyle::default()
            },
            vec![
                nodes::boxed(
                    NodeStyle {
                        axis: Axis::Vertical,
                        gap: Some(3),
                        flex_grow: Some(1),
                        ..NodeStyle::default()
                    },
                    vec![
                        nodes::bold("No cached repository catalog yet", TextSize::Sm, UiTone::Default),
                        nodes::text(
                            "Sync your configured repositories to fetch signed plugin indexes and verify Ed25519 signatures.",
                            TextSize::Xs,
                            UiTone::Muted,
                        ),
                    ],
                ),
                sync,
            ],
        )],
    )
}

fn catalog_list(items: &[&CatalogItemView]) -> UiNode {
    let mut rows = Vec::new();
    for (idx, item) in items.iter().enumerate() {
        if idx > 0 {
            rows.push(UiNode::Divider);
        }
        rows.push(catalog_row(item));
    }
    nodes::boxed(group_style(), rows)
}

fn catalog_row(item: &CatalogItemView) -> UiNode {
    let mut title_items = vec![
        nodes::bold(&item.name, TextSize::Sm, UiTone::Default),
        nodes::badge(format!("v{}", item.version), UiTone::Muted),
        nodes::badge(&item.repo_name, UiTone::Accent),
    ];
    if item.size_bytes > 0 {
        let kb = item.size_bytes.div_ceil(1024);
        title_items.push(nodes::text(format!("{kb} KB"), TextSize::Xs, UiTone::Muted));
    }
    let summary = if item.summary.trim().is_empty() {
        item.id.clone()
    } else {
        format!("{} · {}", item.id, item.summary)
    };
    let info = nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(3),
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        vec![
            nodes::row(6, title_items),
            nodes::text(summary, TextSize::Xs, UiTone::Muted),
        ],
    );
    nodes::boxed(
        row_style(16, 12),
        vec![icon_tile("package"), info, catalog_action(item)],
    )
}

fn catalog_action(item: &CatalogItemView) -> UiNode {
    let payload = json!({ "plugin_id": &item.id, "repo_id": &item.repo_id });
    match item.status.as_str() {
        "incompatible" => nodes::badge(
            format!("Requires host v{}", item.min_contracts_version),
            UiTone::Warning,
        ),
        "update_available" => Action::new(
            &format!("repo-update-{}", item.id),
            SERVICE,
            "install_repo_plugin",
        )
        .icon("download")
        .label(&format!("Update v{}", item.version))
        .variant(ButtonVariant::Primary)
        .payload(payload)
        .build(),
        "installed" => nodes::row(
            6,
            vec![
                nodes::badge("Installed", UiTone::Success),
                Action::new(
                    &format!("repo-reinstall-{}", item.id),
                    SERVICE,
                    "install_repo_plugin",
                )
                .icon("refresh-cw")
                .tooltip("Reinstall WASM from repo")
                .variant(ButtonVariant::Icon)
                .payload(payload)
                .build(),
            ],
        ),
        _ => Action::new(
            &format!("repo-install-{}", item.id),
            SERVICE,
            "install_repo_plugin",
        )
        .icon("download")
        .label("Install")
        .variant(ButtonVariant::Primary)
        .payload(payload)
        .build(),
    }
}

fn auto_update_card(repos: &ReposState) -> UiNode {
    let copy = nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(2),
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        vec![
            nodes::bold("Auto-update plugins on sync", TextSize::Sm, UiTone::Default),
            nodes::text(
                "Verify Ed25519 signatures and SHA-256 hashes, then hot-swap compatible updates without restarting.",
                TextSize::Xs,
                UiTone::Muted,
            ),
        ],
    );
    let toggle = UiNode::ToggleSwitch {
        id: "repos-auto-update-toggle".to_owned(),
        label: None,
        checked: repos.auto_update,
        service: SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "set_plugin_auto_update".to_owned(),
        payload: json!({}),
    };
    nodes::boxed(
        group_style(),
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
            vec![copy, toggle],
        )],
    )
}

fn repo_input(field_id: &str, placeholder: &str, icon: &str, submit: Option<&str>) -> UiNode {
    nodes::boxed(
        NodeStyle {
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        vec![UiNode::TextInput {
            field_id: field_id.to_owned(),
            placeholder: placeholder.to_owned(),
            value: String::new(),
            icon: Some(icon.to_owned()),
            shortcut_hint: None,
            masked: false,
            service: SERVICE.to_owned(),
            plugin_id: ID.to_owned(),
            submit_action: submit.map(str::to_owned),
        }],
    )
}

fn add_repo_card() -> UiNode {
    let url_input = repo_input(
        "repo_add_url",
        "https://plugins.example.com",
        "globe",
        Some("add_plugin_repo"),
    );
    let fp_input = repo_input(
        "repo_add_fingerprint",
        "Optional Ed25519 fingerprint (TOFU if blank)",
        "shield-check",
        None,
    );
    let add = Action::new("repo-add-submit", SERVICE, "add_plugin_repo")
        .icon("plus")
        .label("Add repository")
        .variant(ButtonVariant::Primary)
        .fields(&["repo_add_url", "repo_add_fingerprint"])
        .build();
    nodes::boxed(
        group_style(),
        vec![nodes::boxed(
            NodeStyle {
                axis: Axis::Vertical,
                gap: Some(10),
                padding_x: Some(16),
                padding_y: Some(14),
                ..NodeStyle::default()
            },
            vec![
                nodes::bold("Add repository source", TextSize::Sm, UiTone::Default),
                nodes::text(
                    "Add any F-Droid-style Nacho repository URL. Indexes are verified with Ed25519 and binaries are downloaded directly from each plugin's release URL.",
                    TextSize::Xs,
                    UiTone::Muted,
                ),
                nodes::row(8, vec![url_input, add]),
                fp_input,
            ],
        )],
    )
}

fn sources_card(sources: &[RepoSourceView]) -> UiNode {
    if sources.is_empty() {
        return empty_box("No repository sources configured.");
    }
    let mut rows = Vec::new();
    for (idx, src) in sources.iter().enumerate() {
        if idx > 0 {
            rows.push(UiNode::Divider);
        }
        rows.push(source_row(src));
    }
    nodes::boxed(group_style(), rows)
}

fn source_controls(src: &RepoSourceView) -> UiNode {
    nodes::row(
        8,
        vec![
            Action::new(&format!("repo-sync-{}", src.id), SERVICE, "refresh_plugin_repos")
                .icon("refresh-cw")
                .tooltip("Sync this repository")
                .variant(ButtonVariant::Icon)
                .payload(json!({ "repo_id": &src.id }))
                .build(),
            UiNode::ToggleSwitch {
                id: format!("repo-toggle-{}", src.id),
                label: None,
                checked: src.enabled,
                service: SERVICE.to_owned(),
                plugin_id: ID.to_owned(),
                action_id: "toggle_plugin_repo".to_owned(),
                payload: json!({ "repo_id": &src.id }),
            },
            Action::new(&format!("repo-remove-{}", src.id), SERVICE, "remove_plugin_repo")
                .icon("trash")
                .tooltip("Remove repository")
                .variant(ButtonVariant::Icon)
                .payload(json!({ "repo_id": &src.id }))
                .build(),
        ],
    )
}

fn source_row(src: &RepoSourceView) -> UiNode {
    let dot_tone = if src.last_error.is_some() {
        UiTone::Danger
    } else if src.enabled {
        UiTone::Success
    } else {
        UiTone::Muted
    };
    let title = nodes::row(
        6,
        vec![
            UiNode::StatusDot {
                tone: dot_tone,
                size: Some(6),
            },
            nodes::bold(&src.name, TextSize::Sm, UiTone::Default),
            nodes::badge(format!("{} plugins", src.plugin_count), UiTone::Muted),
        ],
    );
    let mut lines = vec![title, nodes::text(&src.url, TextSize::Xs, UiTone::Muted)];
    if !src.fingerprint.is_empty() {
        lines.push(UiNode::RichText {
            value: format!("Ed25519 · {}", src.fingerprint),
            size: TextSize::Xs,
            tone: UiTone::Muted,
            bold: false,
            mono: true,
        });
    }
    if let Some(err) = src.last_error.as_deref() {
        lines.push(nodes::text(format!("Sync error: {err}"), TextSize::Xs, UiTone::Danger));
    }
    let info = nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(3),
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        lines,
    );
    nodes::boxed(
        row_style(16, 13),
        vec![icon_tile("globe"), info, source_controls(src)],
    )
}

fn empty_box(text: &str) -> UiNode {
    nodes::boxed(
        group_style(),
        vec![nodes::boxed(
            row_style(16, 16),
            vec![nodes::text(text, TextSize::Sm, UiTone::Muted)],
        )],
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

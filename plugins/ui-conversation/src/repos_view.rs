use nacho_contracts::services;
use nacho_contracts::ui::{
    Align, Axis, BorderSide, ButtonVariant, FontWeightSpec, Justify, NodeColors, NodeStyle,
    SurfaceBg, TextSize, UiNode, UiTone,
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
pub(crate) struct RepoAuthMethodView {
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub scopes: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub(crate) struct RepoAuthView {
    #[serde(default)]
    pub allowed_hosts: Vec<String>,
    #[serde(default)]
    pub methods: Vec<RepoAuthMethodView>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum RepoAuthStateView {
    #[default]
    None,
    SignedOut,
    PendingDevice {
        #[serde(default)]
        user_code: String,
        #[serde(default)]
        verification_uri: String,
        #[serde(default)]
        verification_uri_complete: Option<String>,
    },
    SignedIn {
        #[serde(default)]
        method_label: String,
        #[serde(default)]
        identity: Option<String>,
    },
}

#[derive(Debug, Clone, Default, Deserialize)]
pub(crate) struct RepoSourceView {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub owner: String,
    pub url: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub fingerprint: String,
    #[serde(default)]
    pub last_error: Option<String>,
    #[serde(default)]
    pub plugin_count: usize,
    #[serde(default)]
    pub auth: Option<RepoAuthView>,
    #[serde(default)]
    pub auth_state: RepoAuthStateView,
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
    pub repo_owner: String,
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
        catalog_grid(&items)
    };
    vec![storefront_banner(repos), browse_toolbar(view, repos), list]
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
    let categories = ["all", "providers", "ui", "runtimes", "tools", "core", "themes"];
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
        "themes" => "Themes",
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
        || item.repo_owner.to_ascii_lowercase().contains(&query)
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

struct CategoryTheme {
    icon: &'static str,
    label: &'static str,
    bg: &'static str,
    border: &'static str,
    fg: &'static str,
    card_hover: &'static str,
}

fn category_theme(category: &str) -> CategoryTheme {
    match category.trim().to_ascii_lowercase().as_str() {
        "providers" => CategoryTheme {
            icon: "cpu",
            label: "Providers",
            bg: "#f59e0b26",
            border: "#f59e0b55",
            fg: "#fbbf24",
            card_hover: "#f59e0b14",
        },
        "ui" => CategoryTheme {
            icon: "layout-grid",
            label: "UI",
            bg: "#8b5cf626",
            border: "#a78bfa55",
            fg: "#c4b5fd",
            card_hover: "#8b5cf614",
        },
        "runtimes" => CategoryTheme {
            icon: "cloud",
            label: "Runtimes",
            bg: "#06b6d426",
            border: "#22d3ee55",
            fg: "#67e8f9",
            card_hover: "#06b6d414",
        },
        "tools" => CategoryTheme {
            icon: "wrench",
            label: "Tools",
            bg: "#10b98126",
            border: "#34d39955",
            fg: "#6ee7b7",
            card_hover: "#10b98114",
        },
        "core" => CategoryTheme {
            icon: "layers",
            label: "Core",
            bg: "#3b82f626",
            border: "#60a5fa55",
            fg: "#93c5fd",
            card_hover: "#3b82f614",
        },
        "themes" => CategoryTheme {
            icon: "palette",
            label: "Themes",
            bg: "#ec489926",
            border: "#f472b655",
            fg: "#f9a8d4",
            card_hover: "#ec489914",
        },
        _ => CategoryTheme {
            icon: "package",
            label: "Plugin",
            bg: "#6366f124",
            border: "#818cf850",
            fg: "#a5b4fc",
            card_hover: "#6366f112",
        },
    }
}

fn storefront_banner(repos: &ReposState) -> UiNode {
    let active_repos = repos.sources.iter().filter(|s| s.enabled).count();
    let subtitle = format!(
        "{} signed WASM plugins across {} active repositories · Ed25519 verified",
        repos.catalog.len(),
        active_repos
    );
    let badge = color_pill("OFFICIAL STORE", "#ff6b2c2a", "#ff6b2c66", "#ffb088");
    let title = UiNode::RichText {
        value: "Discover Plugins".to_owned(),
        size: TextSize::Lg,
        tone: UiTone::Default,
        bold: true,
        mono: false,
        color: None,
        size_px: Some(18),
        weight: Some(FontWeightSpec::Bold),
    };
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            justify: Some(Justify::Between),
            gap: Some(14),
            padding_x: Some(18),
            padding_y: Some(16),
            radius: Some(14),
            border: Some(BorderSide::All),
            colors: Some(NodeColors {
                bg: Some("#1c1732".to_owned()),
                border: Some("#8b5cf648".to_owned()),
                hover_bg: None,
                hover_border: None,
                text: None,
                hover_text: None,
            }),
            ..NodeStyle::default()
        },
        vec![
            nodes::boxed(
                NodeStyle {
                    axis: Axis::Vertical,
                    gap: Some(5),
                    flex_grow: Some(1),
                    ..NodeStyle::default()
                },
                vec![
                    nodes::row(8, vec![badge, title]),
                    nodes::text(subtitle, TextSize::Xs, UiTone::Muted),
                ],
            ),
            colored_icon_tile("sparkles", "#ff6b2c2e", "#ff6b2c66", "#ff8b52", 42),
        ],
    )
}

fn catalog_grid(items: &[&CatalogItemView]) -> UiNode {
    UiNode::Grid {
        columns: 2,
        gap: 12,
        children: items.iter().map(|item| catalog_card(item)).collect(),
    }
}

fn catalog_card_head(item: &CatalogItemView, theme: &CategoryTheme) -> UiNode {
    let byline = if !item.repo_owner.trim().is_empty() {
        format!("by {} · {}", item.repo_owner.trim(), item.repo_name)
    } else {
        item.repo_name.clone()
    };
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            gap: Some(11),
            ..NodeStyle::default()
        },
        vec![
            colored_icon_tile(theme.icon, theme.bg, theme.border, theme.fg, 40),
            nodes::boxed(
                NodeStyle {
                    axis: Axis::Vertical,
                    gap: Some(2),
                    flex_grow: Some(1),
                    ..NodeStyle::default()
                },
                vec![
                    nodes::bold(&item.name, TextSize::Sm, UiTone::Default),
                    nodes::text(byline, TextSize::Xs, UiTone::Muted),
                ],
            ),
            color_pill(theme.label, theme.bg, theme.border, theme.fg),
        ],
    )
}

fn catalog_card(item: &CatalogItemView) -> UiNode {
    let theme = category_theme(&item.category);
    let summary = if item.summary.trim().is_empty() {
        item.id.clone()
    } else {
        item.summary.clone()
    };
    let size_label = if item.size_bytes > 0 {
        format!("v{} · {} KB", item.version, item.size_bytes.div_ceil(1024))
    } else {
        format!("v{}", item.version)
    };
    let foot = nodes::justify_row(
        8,
        Justify::Between,
        vec![
            nodes::text(size_label, TextSize::Xs, UiTone::Muted),
            catalog_action(item),
        ],
    );
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(11),
            padding_x: Some(15),
            padding_y: Some(14),
            radius: Some(14),
            bg: Some(SurfaceBg::Card),
            border: Some(BorderSide::All),
            full_height: true,
            colors: Some(NodeColors {
                bg: None,
                border: Some(theme.border.to_owned()),
                hover_bg: Some(theme.card_hover.to_owned()),
                hover_border: Some(theme.fg.to_owned()),
                text: None,
                hover_text: None,
            }),
            ..NodeStyle::default()
        },
        vec![
            catalog_card_head(item, &theme),
            nodes::text(summary, TextSize::Xs, UiTone::Muted),
            UiNode::Spacer,
            foot,
        ],
    )
}

fn colored_icon_tile(icon: &str, bg: &str, border: &str, fg: &str, size: u16) -> UiNode {
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            width: Some(size),
            height: Some(size),
            radius: Some(11),
            border: Some(BorderSide::All),
            align: Some(Align::Center),
            justify: Some(Justify::Center),
            colors: Some(NodeColors {
                bg: Some(bg.to_owned()),
                border: Some(border.to_owned()),
                hover_bg: None,
                hover_border: None,
                text: None,
                hover_text: None,
            }),
            ..NodeStyle::default()
        },
        vec![UiNode::Icon {
            name: icon.to_owned(),
            size: Some(size / 2 - 2),
            tone: UiTone::Default,
            color: Some(fg.to_owned()),
        }],
    )
}

fn color_pill(label: &str, bg: &str, border: &str, fg: &str) -> UiNode {
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            padding_x: Some(8),
            padding_y: Some(2),
            radius: Some(99),
            border: Some(BorderSide::All),
            colors: Some(NodeColors {
                bg: Some(bg.to_owned()),
                border: Some(border.to_owned()),
                hover_bg: None,
                hover_border: None,
                text: None,
                hover_text: None,
            }),
            ..NodeStyle::default()
        },
        vec![UiNode::RichText {
            value: label.to_owned(),
            size: TextSize::Xs,
            tone: UiTone::Default,
            bold: true,
            mono: false,
            color: Some(fg.to_owned()),
            size_px: Some(10),
            weight: Some(FontWeightSpec::Semibold),
        }],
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
                    "Add any F-Droid-style Nacho repository URL. Indexes are verified with Ed25519, binaries download directly from release URLs, and private repos advertise browser or account sign-in automatically.",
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

fn source_auth_badge(src: &RepoSourceView) -> Option<UiNode> {
    match &src.auth_state {
        RepoAuthStateView::SignedIn { identity, .. } => {
            let label = match identity.as_deref().filter(|s| !s.is_empty()) {
                Some(id) => format!("Signed in · {id}"),
                None => "Signed in".to_owned(),
            };
            Some(nodes::badge(label, UiTone::Success))
        }
        RepoAuthStateView::PendingDevice { .. } => {
            Some(nodes::badge("Waiting for approval", UiTone::Warning))
        }
        RepoAuthStateView::SignedOut
            if src.auth.as_ref().is_some_and(|a| !a.methods.is_empty()) =>
        {
            Some(nodes::badge("Sign in required", UiTone::Accent))
        }
        _ => None,
    }
}

fn source_auth_section(src: &RepoSourceView) -> Option<UiNode> {
    match &src.auth_state {
        RepoAuthStateView::SignedIn { method_label, .. } => {
            let detail = if method_label.is_empty() {
                "Authenticated session active".to_owned()
            } else {
                format!("Authenticated via {method_label}")
            };
            Some(nodes::row(
                8,
                vec![
                    nodes::text(detail, TextSize::Xs, UiTone::Muted),
                    Action::new(
                        &format!("repo-sign-out-{}", src.id),
                        SERVICE,
                        "sign_out_plugin_repo",
                    )
                    .icon("log-out")
                    .label("Sign out")
                    .variant(ButtonVariant::Ghost)
                    .payload(json!({ "repo_id": &src.id }))
                    .build(),
                ],
            ))
        }
        RepoAuthStateView::PendingDevice {
            user_code,
            verification_uri,
            verification_uri_complete,
        } => Some(pending_device_box(
            &src.id,
            user_code,
            verification_uri_complete.as_deref().unwrap_or(verification_uri),
        )),
        RepoAuthStateView::SignedOut => src.auth.as_ref().and_then(|cfg| sign_in_methods_box(&src.id, cfg)),
        RepoAuthStateView::None => None,
    }
}

fn pending_device_box(repo_id: &str, user_code: &str, open_url: &str) -> UiNode {
    let actions = nodes::row(
        8,
        vec![
            Action::new(&format!("repo-poll-auth-{repo_id}"), SERVICE, "poll_plugin_repo_auth")
                .icon("check")
                .label("Complete sign-in")
                .variant(ButtonVariant::Primary)
                .payload(json!({ "repo_id": repo_id }))
                .build(),
            Action::new(&format!("repo-open-auth-{repo_id}"), SERVICE, "open_repo_auth_url")
                .icon("external-link")
                .label("Open browser")
                .variant(ButtonVariant::Secondary)
                .payload(json!({ "url": open_url }))
                .build(),
            Action::new(&format!("repo-cancel-auth-{repo_id}"), SERVICE, "cancel_plugin_repo_auth")
                .label("Cancel")
                .variant(ButtonVariant::Ghost)
                .payload(json!({ "repo_id": repo_id }))
                .build(),
        ],
    );
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(8),
            padding_x: Some(12),
            padding_y: Some(10),
            radius: Some(8),
            bg: Some(SurfaceBg::Hover),
            border: Some(BorderSide::All),
            ..NodeStyle::default()
        },
        vec![
            nodes::text(
                "Enter this verification code in your browser, then click Complete sign-in:",
                TextSize::Xs,
                UiTone::Muted,
            ),
            UiNode::RichText {
                value: user_code.to_owned(),
                size: TextSize::Lg,
                tone: UiTone::Default,
                bold: true,
                mono: true,
                color: None,
                size_px: None,
                weight: None,
            },
            actions,
        ],
    )
}

fn sign_in_methods_box(repo_id: &str, cfg: &RepoAuthView) -> Option<UiNode> {
    if cfg.methods.is_empty() {
        return None;
    }
    let buttons: Vec<UiNode> = cfg
        .methods
        .iter()
        .enumerate()
        .map(|(idx, method)| {
            let variant = if idx == 0 {
                ButtonVariant::Primary
            } else {
                ButtonVariant::Secondary
            };
            Action::new(
                &format!("repo-auth-{repo_id}-{idx}"),
                SERVICE,
                "start_plugin_repo_auth",
            )
            .icon(method.icon.as_deref().unwrap_or("log-in"))
            .label(&method.label)
            .variant(variant)
            .payload(json!({ "repo_id": repo_id, "method_index": idx }))
            .build()
        })
        .collect();
    let mut children = vec![nodes::row(8, buttons)];
    if let Some(consent) = auth_consent_summary(cfg) {
        children.push(nodes::text(consent, TextSize::Xs, UiTone::Muted));
    }
    Some(nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(6),
            ..NodeStyle::default()
        },
        children,
    ))
}

fn auth_consent_summary(cfg: &RepoAuthView) -> Option<String> {
    let mut parts = Vec::new();
    if !cfg.allowed_hosts.is_empty() {
        parts.push(format!("Hosts: {}", cfg.allowed_hosts.join(", ")));
    }
    let scopes: Vec<&str> = cfg
        .methods
        .iter()
        .flat_map(|m| m.scopes.iter().map(String::as_str))
        .collect();
    if !scopes.is_empty() {
        parts.push(format!("Scopes: {}", scopes.join(", ")));
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

fn source_row_title(src: &RepoSourceView) -> UiNode {
    let dot_tone = if src.last_error.is_some() {
        UiTone::Danger
    } else if src.enabled {
        UiTone::Success
    } else {
        UiTone::Muted
    };
    let mut items = vec![
        UiNode::StatusDot {
            tone: dot_tone,
            size: Some(6),
        },
        nodes::bold(&src.name, TextSize::Sm, UiTone::Default),
    ];
    if !src.owner.trim().is_empty() {
        items.push(color_pill(
            &format!("by {}", src.owner.trim()),
            "#8b5cf624",
            "#a78bfa55",
            "#c4b5fd",
        ));
    }
    items.push(nodes::badge(
        format!("{} plugins", src.plugin_count),
        UiTone::Muted,
    ));
    if let Some(badge) = source_auth_badge(src) {
        items.push(badge);
    }
    nodes::row(6, items)
}

fn source_row(src: &RepoSourceView) -> UiNode {
    let mut lines = vec![
        source_row_title(src),
        nodes::text(&src.url, TextSize::Xs, UiTone::Muted),
    ];
    if !src.fingerprint.is_empty() {
        lines.push(UiNode::RichText {
            value: format!("Ed25519 · {}", src.fingerprint),
            size: TextSize::Xs,
            tone: UiTone::Muted,
            bold: false,
            mono: true,
            color: None,
            size_px: None,
            weight: None,
        });
    }
    if let Some(err) = src.last_error.as_deref() {
        lines.push(nodes::text(format!("Sync error: {err}"), TextSize::Xs, UiTone::Danger));
    }
    if let Some(auth_ui) = source_auth_section(src) {
        lines.push(auth_ui);
    }
    let info = nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(5),
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        lines,
    );
    nodes::boxed(
        row_style(16, 13),
        vec![
            colored_icon_tile("globe", "#06b6d424", "#22d3ee55", "#67e8f9", 36),
            info,
            source_controls(src),
        ],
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

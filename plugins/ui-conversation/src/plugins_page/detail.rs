use super::*;
use crate::art;
use nacho_contracts::ui::UiActionTarget;

pub(super) fn render(
    id: &str,
    view: &PluginsViewState,
    repos: Option<&ReposState>,
    status: &KernelStatus,
    ctx: &PluginContext,
) -> UiNode {
    let rows = content(id, view, repos, status, ctx);
    let body = UiNode::Scroll {
        id: format!("details-{id}-{}", view.confirm_remove),
        style: NodeStyle {
            flex_grow: Some(1),
            ..Default::default()
        },
        mode: Default::default(),
        on_near_start: None,
        on_near_end: None,
        children: vec![UiNode::Column {
            gap: 16,
            children: rows,
        }],
    };
    let back = Action::new("plugins-crumb-root", SERVICE, "browse_plugins")
        .label("Back")
        .icon("arrow-left")
        .variant(ButtonVariant::Ghost)
        .build();
    UiNode::Overlay {
        id: "plugin-details".into(),
        dim_backdrop: true,
        dismiss: Some(UiActionTarget {
            service: SERVICE.into(),
            plugin_id: ID.into(),
            action_id: "browse_plugins".into(),
            payload: Value::Null,
        }),
        children: vec![nodes::boxed(
            NodeStyle {
                width: Some(568),
                height: Some(548),
                gap: Some(12),
                padding_x: Some(20),
                padding_y: Some(16),
                bg: Some(SurfaceBg::Panel),
                radius: Some(14),
                border: Some(nacho_contracts::ui::BorderSide::All),
                ..Default::default()
            },
            vec![nodes::row(8, vec![back]), body],
        )],
    }
}

fn content(
    id: &str,
    view: &PluginsViewState,
    repos: Option<&ReposState>,
    status: &KernelStatus,
    ctx: &PluginContext,
) -> Vec<UiNode> {
    let live = status.plugins.iter().find(|row| row.id == id);
    let entry = ctx.catalog.get(id);
    let Some(mut item) = entry
        .cloned()
        .or_else(|| live.map(|row| local_item(row, ctx)))
    else {
        return vec![repos_view::empty_box("This plugin is no longer available.")];
    };
    if let Some(row) = live {
        item.installed_version = Some(row.version.clone());
        item.requires.clone_from(&row.requires);
        item.provides.clone_from(&row.provides);
    }
    let mut rows = vec![
        header(&item),
        nodes::text(repos_view::purpose(&item), TextSize::Sm, UiTone::Default),
    ];
    if let Some(row) = live {
        let warning = dependents(row, &status.plugins, ctx);
        if !warning.is_empty() {
            rows.push(nodes::text(
                format!(
                    "Disabling or removing this plugin may interrupt {}.",
                    warning.join(", ")
                ),
                TextSize::Sm,
                UiTone::Warning,
            ));
        }
        if view.confirm_remove {
            rows.push(removal(row));
            return rows;
        }
        rows.push(actions(row, ctx));
        if let Some((message, tone)) = state_detail(row) {
            rows.push(nodes::text(message, TextSize::Sm, tone));
        }
    }
    if let Some(entry) = entry.filter(|item| item.status != "installed") {
        rows.push(repos_view::catalog_action(
            entry,
            repos_view::is_updating(repos, id),
        ));
    }
    rows.push(section("Access", access(&item)));
    rows.push(technical(&item, status, ctx, repos));
    if live.is_some() {
        rows.push(UiNode::Divider);
        rows.push(review_action(id));
    }
    rows
}

fn header(item: &CatalogItemView) -> UiNode {
    nodes::row(
        12,
        vec![
            repos_view::tile(item),
            art::display(&repos_view::name(item), 28, false, None),
        ],
    )
}

fn review_action(id: &str) -> UiNode {
    nodes::row(
        8,
        vec![
            Action::new("review-removal", SERVICE, "browse_plugins")
                .label("Review removal")
                .icon("trash")
                .variant(ButtonVariant::Ghost)
                .payload(json!({"detail":id,"confirm_remove":true}))
                .build(),
        ],
    )
}

fn actions(row: &PluginRow, ctx: &PluginContext) -> UiNode {
    let (label, link) = ctx.configuration(&row.id);
    let mut items = vec![
        nodes::text(
            format!(
                "v{} · {}",
                row.version,
                state_badge(row).map_or("Pending", |badge| badge.0)
            ),
            TextSize::Sm,
            UiTone::Muted,
        ),
        state_action(row, "detail-state"),
    ];
    if let Some(link) = link {
        let payload = match link {
            ConfigureLink::Provider(provider_id) => {
                json!({"tab":"agents","provider_id":provider_id})
            }
            ConfigureLink::Runtime => json!({"tab":"runtimes"}),
        };
        items.push(
            Action::new(
                &format!("plugin-config-{}", row.id),
                SERVICE,
                "set_settings_tab",
            )
            .label(&format!("Configure {}", label.unwrap_or_default()))
            .variant(ButtonVariant::Ghost)
            .payload(payload)
            .build(),
        );
    }
    if ctx
        .catalog
        .get(&row.id)
        .is_some_and(|entry| entry.persisted_wasm)
    {
        items.push(
            Action::new("plugin-revert", SERVICE, "revert_plugin")
                .label("Clear WASM override")
                .icon("rotate-ccw")
                .variant(ButtonVariant::Ghost)
                .payload(json!({"plugin_id":row.id}))
                .build(),
        );
    }
    nodes::row(8, items)
}

fn technical(
    item: &CatalogItemView,
    status: &KernelStatus,
    ctx: &PluginContext,
    repos: Option<&ReposState>,
) -> UiNode {
    let mut children = vec![
        section("Package", details(item)),
        section("Dependencies", dependencies(item, status, ctx)),
    ];
    if ctx.catalog.contains_key(&item.id) {
        children.push(security(item, repos));
        if item.status == "installed" {
            children.push(repos_view::catalog_action(
                item,
                repos_view::is_updating(repos, &item.id),
            ));
        }
    }
    UiNode::Collapsible {
        id: format!("technical-{}", item.id),
        title: "Technical details".into(),
        subtitle: None,
        trailing: None,
        icon: Some("code".into()),
        tone: UiTone::Default,
        default_open: false,
        live: false,
        children,
    }
}

fn local_item(row: &PluginRow, ctx: &PluginContext) -> CatalogItemView {
    CatalogItemView {
        id: row.id.clone(),
        version: row.version.clone(),
        provides: row.provides.clone(),
        requires: row.requires.clone(),
        icon: Some(ctx.icon(row).into()),
        ..Default::default()
    }
}

fn section(title: &str, mut items: Vec<UiNode>) -> UiNode {
    items.insert(0, nodes::bold(title, TextSize::Base, UiTone::Default));
    nodes::boxed(
        NodeStyle {
            gap: Some(12),
            padding_x: Some(18),
            padding_y: Some(18),
            ..group_style()
        },
        items,
    )
}

fn dependents(row: &PluginRow, plugins: &[PluginRow], ctx: &PluginContext) -> Vec<String> {
    plugins
        .iter()
        .filter(|other| {
            row.id != other.id
                && !is_disabled(other)
                && other
                    .requires
                    .iter()
                    .any(|service| row.provides.contains(service))
        })
        .map(|other| ctx.name(&other.id))
        .collect()
}

fn removal(row: &PluginRow) -> UiNode {
    section(
        "Remove this plugin?",
        vec![
            nodes::text(
                "Unload this plugin from the running session. Persisted overrides are managed separately.",
                TextSize::Sm,
                UiTone::Muted,
            ),
            nodes::row(
                8,
                vec![
                    Action::new("remove-cancel", SERVICE, "browse_plugins")
                        .label("Cancel")
                        .payload(json!({"detail":row.id}))
                        .build(),
                    Action::new("remove-confirm", SERVICE, "unload_plugin")
                        .label("Remove")
                        .variant(ButtonVariant::Danger)
                        .payload(json!({"plugin_id":row.id}))
                        .build(),
                ],
            ),
        ],
    )
}

fn access(item: &CatalogItemView) -> Vec<UiNode> {
    if item.requires.is_empty() {
        return vec![nodes::text(
            "No required services declared.",
            TextSize::Sm,
            UiTone::Muted,
        )];
    }
    item.requires
        .iter()
        .map(|service| {
            let label = match service.as_str() {
                services::STORAGE => "Read and save stored data",
                services::HTTP => "Make network requests",
                services::EXEC => "Run commands",
                services::KERNEL_CONTROL => "Manage running plugins",
                services::PROJECTS => "Access projects and workspaces",
                services::SESSION => "Read and update conversations",
                services::ACCOUNTS => "Request connected account access",
                services::WORKSPACE => "Read and edit workspace files",
                services::PROVIDERS => "Access configured models",
                _ => {
                    return nodes::text(
                        format!(
                            "Use {}",
                            repos_view::title(service.trim_start_matches("service."))
                        ),
                        TextSize::Sm,
                        UiTone::Default,
                    );
                }
            };
            nodes::text(label, TextSize::Sm, UiTone::Default)
        })
        .collect()
}

fn dependencies(item: &CatalogItemView, status: &KernelStatus, ctx: &PluginContext) -> Vec<UiNode> {
    let mut rows = Vec::new();
    for service in &item.requires {
        let owner = status
            .plugins
            .iter()
            .filter(|row| row.provides.contains(service))
            .max_by_key(|row| is_active(row));
        let available = ctx.catalog.values().find(|p| p.provides.contains(service));
        let link = owner.map(|p| &p.id).or_else(|| available.map(|p| &p.id));
        let Some(id) = link else {
            rows.push(kv(service, "No provider listed"));
            continue;
        };
        let label = owner.map_or("Not installed", |p| {
            state_badge(p).map_or("Active", |v| v.0)
        });
        rows.push(nodes::text(service, TextSize::Xs, UiTone::Muted));
        rows.push(
            Action::new(&format!("dependency-{service}"), SERVICE, "browse_plugins")
                .label(&format!("{} · {label}", ctx.name(id)))
                .icon("arrow-right")
                .variant(ButtonVariant::Ghost)
                .payload(json!({"detail":id}))
                .build(),
        );
    }
    if rows.is_empty() {
        rows.push(nodes::text(
            "No dependencies declared.",
            TextSize::Sm,
            UiTone::Muted,
        ));
    }
    rows
}

fn kv(key: &str, value: &str) -> UiNode {
    UiNode::KeyValue {
        key: key.to_owned(),
        value: value.to_owned(),
    }
}

fn security(item: &CatalogItemView, repos: Option<&ReposState>) -> UiNode {
    let key = repos
        .and_then(|r| r.sources.iter().find(|s| s.id == item.repo_id))
        .map(|s| s.fingerprint.as_str());
    let mut children = Vec::new();
    for (label, value) in [
        ("Ed25519 signing key", key.unwrap_or_default()),
        ("SHA-256", &item.sha256),
        ("Binary", &item.wasm_url),
    ] {
        if value.is_empty() {
            continue;
        }
        children.push(nodes::bold(label, TextSize::Sm, UiTone::Default));
        children.push(UiNode::SelectableText {
            id: format!("security-{}-{label}", item.id),
            value: value.to_owned(),
            size: TextSize::Xs,
            tone: UiTone::Muted,
        });
    }
    UiNode::Collapsible {
        id: format!("security-{}", item.id),
        title: "Security".into(),
        subtitle: Some("Ed25519 · SHA-256".into()),
        icon: Some("shield-check".into()),
        trailing: None,
        tone: UiTone::Default,
        default_open: false,
        live: false,
        children,
    }
}

fn details(item: &CatalogItemView) -> Vec<UiNode> {
    let mut rows = vec![kv("Plugin ID", &item.id), kv("Version", &item.version)];
    for (key, value) in [
        ("Repository", &item.repo_name),
        ("Owner", &item.repo_owner),
        ("Source", &item.source_url),
        ("Requires contracts", &item.min_contracts_version),
        ("Provides", &item.provides.join(", ")),
    ] {
        if !value.is_empty() {
            rows.push(kv(key, value));
        }
    }
    if let Some(v) = &item.installed_version
        && v != &item.version
    {
        rows.push(kv("Installed version", v));
    }
    if item.size_bytes > 0 {
        rows.push(kv("Download size", &format!("{} bytes", item.size_bytes)));
    }
    rows
}

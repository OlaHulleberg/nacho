use super::*;
use crate::art;

pub(super) fn render(
    id: &str,
    view: &PluginsViewState,
    repos: Option<&ReposState>,
    status: &KernelStatus,
    ctx: &PluginContext,
) -> Vec<UiNode> {
    let mut rows = vec![
        Action::new("plugin-details-back", SERVICE, "browse_plugins")
            .label("Back to plugins")
            .icon("arrow-left")
            .variant(ButtonVariant::Ghost)
            .build(),
    ];
    let live = status.plugins.iter().find(|row| row.id == id);
    let entry = repos.and_then(|r| r.catalog.iter().find(|entry| entry.id == id));
    let Some(item) = entry.cloned().or_else(|| live.map(local_item)) else {
        rows.push(repos_view::empty_box("This plugin is no longer available."));
        return rows;
    };
    let mut head = vec![
        repos_view::tile(&item),
        art::display(&repos_view::name(&item), 34, false, None),
    ];
    if entry.is_some() && live.is_none() {
        head.push(repos_view::catalog_action(&item));
    }
    rows.push(nodes::row(14, head));
    rows.push(nodes::text(&item.summary, TextSize::Base, UiTone::Muted));
    if let Some(row) = live {
        let warning = dependents(row, &status.plugins);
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
        rows.push(plugin_row(row, ctx));
        if view.confirm_remove {
            rows.push(removal(row));
        }
        if let Some(entry) = entry
            && entry.status == "installed"
        {
            rows.push(repos_view::catalog_action(entry));
        }
    }
    rows.push(section("Access", access(&item)));
    rows.push(section("Dependencies", dependencies(&item, status, repos)));
    if entry.is_some() {
        rows.push(security(&item, repos));
    }
    rows.push(section("Details", details(&item)));
    rows
}

fn local_item(row: &PluginRow) -> CatalogItemView {
    CatalogItemView {
        id: row.id.clone(),
        version: row.version.clone(),
        provides: row.provides.clone(),
        requires: row.requires.clone(),
        icon: Some(fallback_icon(row).into()),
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

fn dependents(row: &PluginRow, plugins: &[PluginRow]) -> Vec<String> {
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
        .map(|other| other.id.clone())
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
                _ => "Use an application service",
            };
            kv(label, service)
        })
        .collect()
}

fn dependencies(item: &CatalogItemView, status: &KernelStatus, repos: Option<&ReposState>) -> Vec<UiNode> {
    let mut rows = Vec::new();
    for service in &item.requires {
        let owner = status
            .plugins
            .iter()
            .filter(|row| row.provides.contains(service))
            .max_by_key(|row| is_active(row));
        let available = repos.and_then(|r| r.catalog.iter().find(|p| p.provides.contains(service)));
        let link = owner.map(|p| &p.id).or_else(|| available.map(|p| &p.id));
        let Some(id) = link else {
            rows.push(kv(service, "No provider listed"));
            continue;
        };
        let label = owner.map_or("Not installed", |p| state_badge(p).map_or("Active", |v| v.0));
        rows.push(
            Action::new(&format!("dependency-{service}"), SERVICE, "browse_plugins")
                .label(&format!("{service} · {id} · {label}"))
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
    if let Some(v) = &item.installed_version {
        rows.push(kv("Installed version", v));
    }
    if item.size_bytes > 0 {
        rows.push(kv("Download size", &format!("{} bytes", item.size_bytes)));
    }
    rows
}

use super::*;
use crate::managed::Entry;
use nacho_contracts::managed_updates::{ManagedUpdate, UpdateStatus};
use serde_json::json;

fn section_card(title: &str, rows: Vec<UiNode>) -> UiNode {
    UiNode::Column {
        gap: 8,
        children: vec![
            rich_text(title, TextSize::Base, UiTone::Default, true),
            card(rows),
        ],
    }
}

pub(super) fn section(page: &Page) -> UiNode {
    let rows = page
        .entries
        .iter()
        .enumerate()
        .map(|(i, entry)| {
            let key = entry.key();
            let item = &entry.item;
            let status = page.live.status(&key, item.status);
            let mut children = vec![details(page, &key, &item.label, &description(item), status)];
            match status {
                UpdateStatus::Updating => children.push(UiNode::Spinner {
                    label: None,
                    size: Some(16),
                }),
                UpdateStatus::Unavailable => {
                    if let Some(tab) = page.setup {
                        children.push(settings_link(
                            format!("managed-setup-{key}"),
                            tab,
                            "Set up host",
                            "arrow-right",
                            &format!("Set up host for {}", item.label),
                        ));
                    }
                }
                UpdateStatus::Pinned => {}
                _ if item.can_apply => {
                    children.push(button(
                        entry,
                        "apply",
                        Some("Update".into()),
                        ButtonVariant::Secondary,
                    ));
                }
                _ => children.push(button(entry, "check", None, ButtonVariant::Icon)),
            }
            if item.auto_update {
                let checked = item
                    .remote_auto_update
                    .unwrap_or_else(|| !page.st.held.contains(&key));
                children.push(switch(Some(&key), checked));
            }
            let divider = i + 1 < page.entries.len();
            if let Some(note) = &item.message {
                UiNode::Column {
                    gap: 2,
                    children: vec![
                        line(children, false),
                        line(
                            vec![rich_text(note, TextSize::Xs, UiTone::Muted, false)],
                            divider,
                        ),
                    ],
                }
            } else {
                line(children, divider)
            }
        })
        .collect();
    section_card("Managed components", rows)
}

fn description(item: &ManagedUpdate) -> String {
    let mut detail = format!("{}  ·  {}", item.category, item.target);
    if let Some(v) = versions(item) {
        detail.push_str(&format!("  ·  {v}"));
    }
    detail
}

fn details(page: &Page, key: &str, name: &str, detail: &str, status: UpdateStatus) -> UiNode {
    let (label, tone) = match status {
        UpdateStatus::Updating => ("Updating…", UiTone::Accent),
        _ if page.live.deferred.contains(key) => ("Deferred while busy", UiTone::Warning),
        UpdateStatus::Unchecked => ("Not checked", UiTone::Muted),
        UpdateStatus::Current => ("Up to date", UiTone::Success),
        UpdateStatus::Available => ("Update available", UiTone::Accent),
        UpdateStatus::Failed => ("Failed", UiTone::Danger),
        UpdateStatus::Pinned => ("Pinned", UiTone::Muted),
        UpdateStatus::Unavailable => ("Unavailable", UiTone::Muted),
    };
    boxed(
        NodeStyle {
            axis: Axis::Vertical,
            flex_grow: Some(1),
            gap: Some(3),
            ..Default::default()
        },
        vec![
            rich_text(name, TextSize::Sm, UiTone::Default, true),
            UiNode::Row {
                gap: 8,
                children: vec![
                    rich_text(label, TextSize::Xs, tone, false),
                    rich_text(detail, TextSize::Xs, UiTone::Muted, false),
                ],
            },
        ],
    )
}

pub(super) fn plugins(page: &Page) -> UiNode {
    let catalog = page.catalog;
    let rows: Vec<_> = catalog
        .catalog
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let key = p.key();
            let base = if catalog.updating_plugins.contains(&p.id) {
                UpdateStatus::Updating
            } else {
                match p.status.as_str() {
                    "update_available" => UpdateStatus::Available,
                    "installed" => UpdateStatus::Current,
                    _ => UpdateStatus::Unavailable,
                }
            };
            let status = page.live.status(&key, base);
            let mut detail = format!("v{}", p.installed_version.as_deref().unwrap_or_default());
            if p.status == "update_available" {
                detail.push_str(&format!("  →  v{}", p.version));
            }
            let mut children = vec![details(page, &key, p.label(), &detail, status)];
            if p.status == "update_available" && status != UpdateStatus::Updating {
                children.push(UiNode::ActionButton {
                    id: format!("app-updater-install-{}", p.id),
                    label: Some("Update".into()),
                    icon: Some("download".into()),
                    tooltip: Some(format!("Update {}", p.label())),
                    variant: ButtonVariant::Secondary,
                    service: UI_SERVICE.into(),
                    plugin_id: ID.into(),
                    action_id: "update_plugin".into(),
                    payload: json!({"id":p.id}),
                    field_ids: vec![],
                    disabled: false,
                    loading: false,
                });
            }
            children.push(switch(Some(&key), !page.st.held.contains(&key)));
            line(children, i + 1 < catalog.catalog.len())
        })
        .collect();
    plugin_section(catalog, rows)
}

fn plugin_section(catalog: &crate::inventory::Catalog, mut rows: Vec<UiNode>) -> UiNode {
    let visible = catalog
        .catalog
        .iter()
        .take_while(|p| p.status == "update_available")
        .count()
        .max(4);
    if rows.len() > visible + 2 {
        let rest = rows.split_off(visible);
        rows.push(UiNode::Collapsible {
            id: "app-updater-more-plugins".into(),
            title: format!("{} more plugins", rest.len()),
            subtitle: None,
            trailing: None,
            icon: None,
            tone: UiTone::Default,
            default_open: false,
            live: false,
            children: rest,
        });
    }
    section_card("Plugins", rows)
}

fn revision(version: Option<&str>, build: Option<&str>) -> Option<String> {
    match (version, build) {
        (Some(v), Some(b)) => Some(format!("{v} ({b})")),
        (Some(v), None) | (None, Some(v)) => Some(v.into()),
        _ => None,
    }
}

fn versions(item: &ManagedUpdate) -> Option<String> {
    let current = revision(
        item.current_version.as_deref(),
        item.current_build_id.as_deref(),
    );
    let latest = revision(
        item.latest_version.as_deref(),
        item.latest_build_id.as_deref(),
    );
    match (current, latest) {
        (Some(old), Some(next)) if old != next => Some(format!("{old}  →  {next}")),
        (Some(old), _) => Some(old),
        (_, Some(next)) => Some(format!("Latest {next}")),
        _ => None,
    }
}

fn button(entry: &Entry, method: &str, label: Option<String>, variant: ButtonVariant) -> UiNode {
    let item = &entry.item;
    let check = method == "check";
    let verb = if check { "Check" } else { "Update" };
    UiNode::ActionButton {
        id: format!("managed-{method}-{}-{}", entry.service, item.id),
        label,
        icon: Some(if check { "refresh-cw" } else { "download" }.into()),
        tooltip: Some(format!("{verb} {}", item.label)),
        variant,
        service: UI_SERVICE.into(),
        plugin_id: ID.into(),
        action_id: format!("managed_{method}"),
        payload: json!({"provider":entry.service,"id":item.id}),
        field_ids: vec![],
        disabled: false,
        loading: false,
    }
}

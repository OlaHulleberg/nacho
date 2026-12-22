use super::*;
use crate::managed::Entry;
use nacho_contracts::managed_updates::UpdateStatus;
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

fn component_visible(page: &Page, entry: &Entry) -> bool {
    let key = entry.key();
    let status = page.live.status(&key, entry.item.status);
    page.live.deferred.contains(&key)
        || matches!(
            status,
            UpdateStatus::Updating | UpdateStatus::Available | UpdateStatus::Failed
        )
}

pub(super) fn available_components(page: &Page) -> usize {
    page.components
        .iter()
        .filter(|entry| {
            let key = entry.key();
            let status = page.live.status(&key, entry.item.status);
            status == UpdateStatus::Available || page.live.deferred.contains(&key)
        })
        .count()
}

pub(super) fn components(page: &Page) -> Option<UiNode> {
    let visible: Vec<&Entry> = page
        .components
        .iter()
        .filter(|entry| component_visible(page, entry))
        .collect();
    if visible.is_empty() {
        return None;
    }
    let rows = visible
        .iter()
        .enumerate()
        .map(|(i, entry)| {
            let key = entry.key();
            let status = page.live.status(&key, entry.item.status);
            let detail = component_detail(entry);
            line(
                vec![details(page, &key, &entry.item.label, &detail, status)],
                i + 1 < visible.len(),
            )
        })
        .collect();
    Some(section_card("Runtime & tools", rows))
}

fn component_detail(entry: &Entry) -> String {
    if let Some(msg) = entry
        .item
        .message
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return msg.to_owned();
    }
    let current = entry
        .item
        .current_version
        .as_deref()
        .or(entry.item.current_build_id.as_deref())
        .unwrap_or_default();
    let latest = entry
        .item
        .latest_version
        .as_deref()
        .or(entry.item.latest_build_id.as_deref())
        .unwrap_or_default();
    match (current.is_empty(), latest.is_empty()) {
        (false, false) if current != latest => format!("{current}  →  {latest}"),
        (true, false) => latest.to_owned(),
        _ => entry.item.target.clone(),
    }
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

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
        || (status == UpdateStatus::Current
            && entry.item.category == "Runtime"
            && entry.item.current_build_id.is_some())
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
            let mut row = vec![details(page, &key, &entry.item.label, &detail, status)];
            row.extend(pause_actions(entry));
            if !page.live.queued(&key)
                && let Some(button) = component_action(entry, status)
            {
                row.push(button);
            }
            line(row, i + 1 < visible.len())
        })
        .collect();
    Some(section_card("Runtime & tools", rows))
}

fn component_action(entry: &Entry, status: UpdateStatus) -> Option<UiNode> {
    if !entry.actionable() || status == UpdateStatus::Updating {
        return None;
    }
    let key = entry.key();
    let failed = status == UpdateStatus::Failed;
    let action_id = if entry.retryable_runtime() {
        "retry_runtime"
    } else {
        "apply_component"
    };
    let (label, icon, verb) = if entry.item.conflicting_turns.unwrap_or_default() > 0 {
        (
            "Pause & Update",
            "pause",
            "Pause affected threads at a step boundary and automatically resume after updating",
        )
    } else if failed {
        ("Retry", "refresh-cw", "Retry updating")
    } else {
        ("Update", "download", "Update")
    };
    Some(UiNode::ActionButton {
        hold_menu: Vec::new(),
        id: format!("app-updater-action-{key}"),
        label: Some(label.into()),
        icon: Some(icon.into()),
        tooltip: Some(format!("{verb} {}", entry.item.label)),
        variant: ButtonVariant::Secondary,
        service: UI_SERVICE.into(),
        plugin_id: ID.into(),
        action_id: action_id.into(),
        payload: json!({"key":key}),
        field_ids: vec![],
        disabled: false,
        loading: false,
    })
}

fn pause_actions(entry: &Entry) -> Vec<UiNode> {
    let mut out = Vec::new();
    if entry.item.active_pause_phase.as_deref() != Some("pausing") {
        return out;
    }
    for (allowed, action, label) in [
        (
            entry.item.can_force_pause,
            "force_pause_update",
            "Pause now",
        ),
        (entry.item.can_cancel, "cancel_update", "Cancel"),
    ] {
        if allowed == Some(true) {
            let key = entry.key();
            out.push(UiNode::ActionButton {
                hold_menu: Vec::new(),
                id: format!("{action}-{key}"),
                label: Some(label.into()),
                icon: None,
                tooltip: Some(label.into()),
                variant: ButtonVariant::Secondary,
                service: UI_SERVICE.into(),
                plugin_id: ID.into(),
                action_id: action.into(),
                payload: json!({"key":key}),
                field_ids: vec![],
                disabled: false,
                loading: false,
            });
        }
    }
    out
}

fn short_build(build: &str) -> &str {
    let Some((prefix, revision)) = build.rsplit_once('-') else {
        return build;
    };
    if revision.len() == 40 && revision.bytes().all(|b| b.is_ascii_hexdigit()) {
        &build[..prefix.len() + 8]
    } else {
        build
    }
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
    if entry.item.category == "Runtime"
        && let Some(build) = entry
            .item
            .current_build_id
            .as_deref()
            .or(entry.item.latest_build_id.as_deref())
    {
        let latest = entry.item.latest_build_id.as_deref().unwrap_or(build);
        if latest == build {
            return short_build(build).to_owned();
        }
        let (from, to) = (short_build(build), short_build(latest));
        return if from == to {
            format!("{build}  →  {latest}")
        } else {
            format!("{from}  →  {to}")
        };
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
        _ if page.live.queued(key) => ("Queued", UiTone::Accent),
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
            if p.status == "update_available"
                && status != UpdateStatus::Updating
                && !page.live.queued(&key)
            {
                children.push(UiNode::ActionButton {
                    hold_menu: Vec::new(),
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

#[test]
fn pause_controls_follow_phase() {
    let mut item = nacho_contracts::managed_updates::ManagedUpdate {
        id: "cli".into(),
        conflicting_turns: Some(1),
        can_apply: true,
        status: nacho_contracts::managed_updates::UpdateStatus::Available,
        ..Default::default()
    };
    let render = |item| {
        let entry = Entry {
            service: "update".into(),
            item,
        };
        json!([
            component_action(&entry, entry.item.status),
            pause_actions(&entry)
        ])
        .to_string()
    };
    assert!(render(item.clone()).contains("Pause & Update"));
    item.status = nacho_contracts::managed_updates::UpdateStatus::Updating;
    item.active_pause_phase = Some("pausing".into());
    item.can_force_pause = Some(true);
    item.can_cancel = Some(true);
    let ui = render(item.clone());
    for label in ["Pause now", "Cancel", "force_pause_update", "cancel_update"] {
        assert!(ui.contains(label));
    }
    item.active_pause_phase = Some("updating".into());
    assert!(!render(item).contains("cancel_update"));
}

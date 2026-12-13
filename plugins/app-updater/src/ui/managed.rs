use nacho_contracts::managed_updates::{ManagedUpdate, ManagedUpdateNotice, UpdateStatus};
use nacho_contracts::ui::{
    Align, Axis, BorderSide, ButtonVariant, NodeStyle, TextSize, UiNode, UiTone,
};
use serde_json::json;

use super::{boxed, card, rich_text, settings_link, strip};
use crate::managed::Entry;
use crate::manifest::{ID, UI_SERVICE};

pub(super) fn section(
    entries: &[Entry],
    setup: Option<&str>,
    result: Option<&ManagedUpdateNotice>,
) -> UiNode {
    let mut children = vec![rich_text(
        "Managed components",
        TextSize::Lg,
        UiTone::Default,
        true,
    )];
    let last = entries.len().saturating_sub(1);
    let mut rows = Vec::new();
    if let Some(result) = result {
        rows.push(notice(result));
    }
    rows.extend(
        entries
            .iter()
            .enumerate()
            .map(|(i, entry)| row(entry, i != last, setup)),
    );
    children.push(card(rows));
    UiNode::Column { gap: 10, children }
}

fn row(entry: &Entry, divider: bool, setup: Option<&str>) -> UiNode {
    let item = &entry.item;
    let mut children = vec![details(item)];
    match item.status {
        UpdateStatus::Updating => children.push(UiNode::Spinner {
            label: None,
            size: Some(16),
        }),
        UpdateStatus::Unavailable => {
            if let Some(tab) = setup {
                children.push(settings_link(
                    format!("managed-setup-{}-{}", entry.service, item.id),
                    tab,
                    "Set up host",
                    "arrow-right",
                    &format!("Set up host for {}", item.label),
                ));
            }
        }
        UpdateStatus::Pinned => {}
        _ => {
            children.push(button(
                entry,
                "check",
                Some("Check".into()),
                ButtonVariant::Ghost,
            ));
            if item.can_apply {
                children.push(button(
                    entry,
                    "apply",
                    Some("Update".into()),
                    ButtonVariant::Primary,
                ));
            }
        }
    }
    boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            gap: Some(6),
            align: Some(Align::Center),
            border: divider.then_some(BorderSide::Bottom),
            padding_y: Some(8),
            ..Default::default()
        },
        children,
    )
}

fn details(item: &ManagedUpdate) -> UiNode {
    let (label, tone) = match item.status {
        UpdateStatus::Unchecked => ("Not checked", UiTone::Muted),
        UpdateStatus::Current => ("Current", UiTone::Success),
        UpdateStatus::Available => ("Update available", UiTone::Accent),
        UpdateStatus::Updating => ("Updating…", UiTone::Accent),
        UpdateStatus::Failed => ("Update failed", UiTone::Danger),
        UpdateStatus::Pinned => ("Pinned", UiTone::Muted),
        UpdateStatus::Unavailable => ("Unavailable", UiTone::Muted),
    };
    let title = UiNode::Row {
        gap: 8,
        children: vec![
            rich_text(&item.label, TextSize::Base, UiTone::Default, true),
            rich_text(label, TextSize::Xs, tone, false),
        ],
    };
    let policy = if item.auto_update {
        "  ·  Automatic"
    } else {
        ""
    };
    let target = format!("{}  ·  {}{policy}", item.category, item.target);
    let mut lines = vec![
        title,
        rich_text(&target, TextSize::Xs, UiTone::Muted, false),
    ];
    if let Some(text) = versions(item) {
        lines.push(rich_text(&text, TextSize::Sm, UiTone::Default, false));
    }
    if let Some(note) = &item.message {
        lines.push(rich_text(note, TextSize::Xs, UiTone::Muted, false));
    }
    boxed(
        NodeStyle {
            axis: Axis::Vertical,
            flex_grow: Some(1),
            gap: Some(4),
            ..Default::default()
        },
        lines,
    )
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

pub(crate) fn sidebar(entries: &[Entry], compact: bool) -> Option<UiNode> {
    let entry = entries
        .iter()
        .find(|row| row.item.status == UpdateStatus::Available && row.item.can_apply)?;
    let (label, variant) = if compact {
        (None, ButtonVariant::Icon)
    } else {
        (
            Some(format!("Update {}", entry.item.label)),
            ButtonVariant::Secondary,
        )
    };
    Some(strip::dock(
        compact,
        vec![button(entry, "apply", label, variant)],
    ))
}

fn notice(notice: &ManagedUpdateNotice) -> UiNode {
    let tone = match (notice.running, notice.warning) {
        (true, _) => UiTone::Default,
        (_, true) => UiTone::Warning,
        _ => UiTone::Success,
    };
    let message = boxed(
        NodeStyle {
            flex_grow: Some(1),
            ..Default::default()
        },
        vec![rich_text(&notice.message, TextSize::Sm, tone, false)],
    );
    let children = if notice.running {
        vec![
            UiNode::Spinner {
                label: None,
                size: Some(16),
            },
            message,
        ]
    } else {
        vec![message, dismiss(notice, false)]
    };
    UiNode::Row { gap: 6, children }
}

pub(super) fn dismiss(notice: &ManagedUpdateNotice, compact: bool) -> UiNode {
    UiNode::ActionButton {
        id: "dismiss-managed-notice".into(),
        label: None,
        icon: Some(
            match (compact, notice.warning) {
                (true, true) => "circle-alert",
                (true, false) => "check",
                _ => "x",
            }
            .into(),
        ),
        tooltip: Some(format!("Dismiss · {}", notice.message)),
        variant: ButtonVariant::Icon,
        service: UI_SERVICE.into(),
        plugin_id: ID.into(),
        action_id: "dismiss_update_notice".into(),
        payload: serde_json::Value::Null,
        field_ids: Vec::new(),
        disabled: false,
        loading: false,
    }
}

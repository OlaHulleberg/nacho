use super::*;
use nacho_contracts::runtime::{RuntimeDeployedResource, RuntimeDeploymentInventory};
use nacho_contracts::ui::FontWeightSpec;
use std::collections::BTreeMap;

pub(super) fn update(inv: &RuntimeDeploymentInventory) -> Option<(&'static str, UiTone)> {
    let has = |status: &str| {
        inv.resources.iter().any(|r| {
            r.status
                .trim_end_matches(['…', '.'])
                .eq_ignore_ascii_case(status)
        })
    };
    if has("update failed") {
        Some(("Update failed", UiTone::Danger))
    } else if has("updating") {
        Some(("Updating", UiTone::Warning))
    } else if has("update deferred") {
        Some(("Update deferred", UiTone::Warning))
    } else if inv.update_available || has("update available") {
        Some(("Update available", UiTone::Warning))
    } else {
        None
    }
}

pub(super) fn details(target: &RuntimeTarget, inv: &RuntimeDeploymentInventory) -> UiNode {
    let active = inv.active_instances;
    let standby = inv.standby_instances;
    let subtitle = match (active, standby) {
        (0, _) => None,
        (_, 0) => Some(format!("{active} active")),
        _ => Some(format!("{active} active · {standby} standby")),
    };
    let trailing = update(inv)
        .map(|(label, _)| label)
        .filter(|label| {
            !description(target)
                .to_lowercase()
                .contains(&label.to_lowercase())
        })
        .map(str::to_owned);
    let disclosure = UiNode::Collapsible {
        id: format!("runtime-details-{}", target.id),
        title: "Details".into(),
        subtitle,
        trailing,
        icon: None,
        tone: UiTone::Muted,
        default_open: false,
        live: false,
        children: vec![content(target, inv)],
    };
    nodes::boxed(
        NodeStyle {
            padding_x: Some(16),
            padding_y: Some(4),
            ..Default::default()
        },
        vec![disclosure],
    )
}

fn content(target: &RuntimeTarget, inv: &RuntimeDeploymentInventory) -> UiNode {
    let mut children = Vec::new();
    let actions = actions(target, inv);
    if !actions.is_empty() {
        children.push(nodes::justify_row(8, Justify::Start, actions));
    }
    let endpoint = inv.endpoint.as_deref().unwrap_or_default().trim();
    if !endpoint.is_empty() {
        let mut value = caption(endpoint);
        if let UiNode::RichText { mono, .. } = &mut value {
            *mono = true;
        }
        children.push(nodes::justify_row(
            8,
            Justify::Start,
            vec![caption("Endpoint"), growing(vec![value])],
        ));
    }
    let mut groups = BTreeMap::new();
    for res in &inv.resources {
        groups
            .entry(res.kind.as_str())
            .or_insert_with(Vec::new)
            .push(res);
    }
    for res in &inv.resources {
        let Some(group) = groups.remove(res.kind.as_str()) else {
            continue;
        };
        if group.len() > 2 {
            append(&mut children, grouped(target, &res.kind, &group, endpoint));
        } else {
            for item in group {
                append(&mut children, resource(item, endpoint, description(target)));
            }
        }
    }
    nodes::boxed(
        NodeStyle {
            gap: Some(8),
            padding_y: Some(8),
            ..Default::default()
        },
        children,
    )
}

fn append(rows: &mut Vec<UiNode>, node: UiNode) {
    if !rows.is_empty() {
        rows.push(UiNode::Divider);
    }
    rows.push(node);
}

fn grouped(
    target: &RuntimeTarget,
    kind: &str,
    items: &[&RuntimeDeployedResource],
    endpoint: &str,
) -> UiNode {
    let mut counts = BTreeMap::new();
    let mut children = vec![];
    for item in items {
        *counts.entry(item.status.as_str()).or_insert(0usize) += 1;
        append(&mut children, resource(item, endpoint, description(target)));
    }
    let summary = counts
        .iter()
        .take(3)
        .map(|(status, count)| format!("{count} {status}"))
        .collect::<Vec<_>>()
        .join(" · ");
    let subtitle = if counts.len() > 3 {
        format!("{summary} · …")
    } else {
        summary
    };
    UiNode::Collapsible {
        id: format!("runtime-resources-{}-{kind}", target.id),
        title: format!("{} {kind}", items.len()),
        subtitle: Some(subtitle),
        trailing: None,
        icon: None,
        tone: UiTone::Muted,
        default_open: false,
        live: false,
        children,
    }
}

fn actions(target: &RuntimeTarget, inv: &RuntimeDeploymentInventory) -> Vec<UiNode> {
    let mut actions = vec![];
    for (id, label, action) in [
        (
            "sleep-all",
            "Sleep active",
            inv.sleep_all_action
                .as_deref()
                .filter(|_| inv.active_instances > 0),
        ),
        ("refresh", "Refresh", inv.refresh_action.as_deref()),
        (
            "update",
            inv.update_label.as_deref().unwrap_or("Update"),
            inv.update_action.as_deref(),
        ),
    ] {
        if let Some(action) = action {
            actions.push(
                Action::new(
                    &format!("runtime-{id}-{}", target.id),
                    &target.service,
                    action,
                )
                .plugin_id(&target.plugin_id)
                .label(label)
                .variant(ButtonVariant::Ghost)
                .build(),
            );
        }
    }
    actions.extend(disconnect::trigger(target));
    actions
}

fn detail<'a>(raw: &'a str, endpoint: &str) -> &'a str {
    let raw = raw.trim();
    raw.strip_prefix(endpoint)
        .unwrap_or(raw)
        .trim_start_matches([' ', '·', '|'])
}

fn resource(res: &RuntimeDeployedResource, endpoint: &str, summary: &str) -> UiNode {
    let tone = match res.tone.as_str() {
        "success" => UiTone::Success,
        "warning" => UiTone::Warning,
        "danger" => UiTone::Danger,
        "accent" => UiTone::Accent,
        _ => UiTone::Muted,
    };
    let mut name = nodes::text(&res.name, TextSize::Xs, UiTone::Default);
    if let UiNode::RichText { weight, .. } = &mut name {
        *weight = Some(FontWeightSpec::Semibold);
    }
    let mut info = vec![nodes::justify_row(
        6,
        Justify::Start,
        vec![
            UiNode::StatusDot {
                tone,
                size: Some(6),
            },
            name,
            caption(&res.kind),
        ],
    )];
    if let Some(raw) = &res.detail {
        let text = detail(raw, endpoint);
        if !text.is_empty() && !summary.contains(text) && !text.eq_ignore_ascii_case(&res.status) {
            info.push(caption(text));
        }
    }
    nodes::justify_row(
        8,
        Justify::Between,
        vec![growing(info), nodes::text(&res.status, TextSize::Xs, tone)],
    )
}

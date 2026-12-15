use std::collections::BTreeMap;

use nacho_contracts::acp_remote::{
    AcpHarnessProfile, AcpHarnessVersionStatus, AcpUpdatePhase, ListAcpRemoteRes,
};
use nacho_contracts::ui::{
    ActionMatch, Align, Axis, BorderSide, ButtonVariant, ExitKind, ExitMotion, Justify, NodeStyle,
    SurfaceBg, TextSize, UiNode, UiTone,
};
use serde_json::{Value, json};

use crate::manifest::{ID, UI_SERVICE};

struct UpdateItem<'a> {
    status: &'a AcpHarnessVersionStatus,
    label: &'a str,
}

struct UpdateGroups<'a> {
    updating: Vec<UpdateItem<'a>>,
    issues: Vec<UpdateItem<'a>>,
    outdated: Vec<UpdateItem<'a>>,
    succeeded: Vec<UpdateItem<'a>>,
}

pub(crate) fn render_sidebar_strip(
    snapshot: &ListAcpRemoteRes,
    dismissed: &BTreeMap<String, String>,
) -> Option<UiNode> {
    let groups = collect_groups(snapshot, dismissed);
    let card = if !groups.updating.is_empty() {
        render_updating_card(&groups.updating)
    } else if !groups.issues.is_empty() {
        render_issue_card(&groups.issues)
    } else if !groups.outdated.is_empty() {
        render_outdated_card(&groups.outdated)
    } else if !groups.succeeded.is_empty() {
        render_succeeded_card(&groups.succeeded)
    } else {
        return None;
    };
    Some(boxed(
        NodeStyle {
            key: Some("acp-remote-update-strip".to_owned()),
            axis: Axis::Vertical,
            padding_x: Some(8),
            padding_y: Some(6),
            exit: Some(Box::new(ExitMotion {
                kind: ExitKind::SlideUp,
                duration_ms: 180,
                collapse: true,
                on: vec![ActionMatch {
                    service: UI_SERVICE.to_owned(),
                    action_id: "dismiss_update".to_owned(),
                }],
            })),
            ..NodeStyle::default()
        },
        vec![card],
    ))
}

pub(crate) fn render_compact_strip(
    snapshot: &ListAcpRemoteRes,
    dismissed: &BTreeMap<String, String>,
) -> Option<UiNode> {
    let groups = collect_groups(snapshot, dismissed);
    let inner = if !groups.updating.is_empty() {
        UiNode::Spinner {
            label: None,
            size: Some(14),
        }
    } else if !groups.issues.is_empty() {
        compact_issue_button(&groups.issues)
    } else if !groups.outdated.is_empty() {
        compact_outdated_button(&groups.outdated)
    } else if !groups.succeeded.is_empty() {
        UiNode::Icon {
            name: "check-circle".to_owned(),
            size: Some(15),
            tone: UiTone::Success,
            color: None,
        }
    } else {
        return None;
    };
    Some(boxed(
        NodeStyle {
            axis: Axis::Vertical,
            padding_y: Some(4),
            align: Some(Align::Center),
            ..NodeStyle::default()
        },
        vec![inner],
    ))
}

fn collect_groups<'a>(
    snapshot: &'a ListAcpRemoteRes,
    dismissed: &BTreeMap<String, String>,
) -> UpdateGroups<'a> {
    let by_id: BTreeMap<&str, &AcpHarnessProfile> = snapshot
        .harnesses
        .iter()
        .map(|h| (h.id.as_str(), h))
        .collect();
    let mut groups = UpdateGroups {
        updating: Vec::new(),
        issues: Vec::new(),
        outdated: Vec::new(),
        succeeded: Vec::new(),
    };
    for status in &snapshot.version_statuses {
        let Some(harness) = by_id.get(status.harness_id.as_str()).copied() else {
            continue;
        };
        let item = UpdateItem {
            status,
            label: harness.label.as_str(),
        };
        match status.phase {
            AcpUpdatePhase::Updating => groups.updating.push(item),
            AcpUpdatePhase::Failed | AcpUpdatePhase::Unchanged => groups.issues.push(item),
            AcpUpdatePhase::Succeeded => groups.succeeded.push(item),
            AcpUpdatePhase::Idle => {
                if can_show_outdated(harness, status, dismissed) {
                    groups.outdated.push(item);
                }
            }
        }
    }
    groups
}

fn can_show_outdated(
    harness: &AcpHarnessProfile,
    status: &AcpHarnessVersionStatus,
    dismissed: &BTreeMap<String, String>,
) -> bool {
    let has_cmd = harness
        .update
        .as_ref()
        .and_then(|u| u.update_command.as_deref())
        .is_some_and(|c| !c.trim().is_empty());
    if !has_cmd || !status.installed || !status.update_available {
        return false;
    }
    match (
        dismissed.get(&status.harness_id).map(String::as_str),
        status.latest_version.as_deref(),
    ) {
        (Some(d), Some(lat)) => d != lat,
        _ => true,
    }
}

fn render_updating_card(items: &[UpdateItem<'_>]) -> UiNode {
    let label = if items.len() == 1 {
        format!("Updating {}…", items[0].label)
    } else {
        format!("Updating {} CLIs…", items.len())
    };
    strip_card(vec![UiNode::Spinner {
        label: Some(label),
        size: Some(14),
    }])
}

fn render_outdated_card(items: &[UpdateItem<'_>]) -> UiNode {
    if items.len() == 1 {
        let item = &items[0];
        let title = format!("{} update", item.label);
        let subtitle = version_arrow(item.status);
        let update_btn = strip_action_btn(StripBtn {
            id: format!("acp-sidebar-upd-{}", item.status.harness_id),
            label: "Update",
            icon: "arrow-up",
            variant: ButtonVariant::Primary,
            action_id: "update_harness",
            payload: json!({ "harness_id": item.status.harness_id }),
        });
        let dismiss_btn = dismiss_button(
            format!("acp-sidebar-dismiss-{}", item.status.harness_id),
            json!({
                "harness_id": item.status.harness_id,
                "latest_version": item.status.latest_version,
            }),
        );
        return strip_card(vec![
            top_line(&title, UiTone::Accent, dismiss_btn),
            bottom_line(&subtitle, update_btn),
        ]);
    }
    let title = format!("{} CLI updates", items.len());
    let names: Vec<&str> = items.iter().map(|item| item.label).collect();
    let subtitle = names.join(", ");
    let update_all = strip_action_btn(StripBtn {
        id: "acp-sidebar-upd-all".to_owned(),
        label: "Update all",
        icon: "arrow-up",
        variant: ButtonVariant::Primary,
        action_id: "update_all_harnesses",
        payload: json!({}),
    });
    let dismiss_btn = dismiss_button("acp-sidebar-dismiss-all".to_owned(), json!({}));
    strip_card(vec![
        top_line(&title, UiTone::Accent, dismiss_btn),
        bottom_line(&subtitle, update_all),
    ])
}

fn render_issue_card(items: &[UpdateItem<'_>]) -> UiNode {
    let first = &items[0];
    let is_failed = first.status.phase == AcpUpdatePhase::Failed;
    let title = if is_failed {
        format!("{} update failed", first.label)
    } else {
        format!("{} unchanged", first.label)
    };
    let tone = if is_failed {
        UiTone::Danger
    } else {
        UiTone::Warning
    };
    let subtitle = first
        .status
        .message
        .clone()
        .unwrap_or_else(|| "Try updating again".to_owned());
    let retry_btn = strip_action_btn(StripBtn {
        id: format!("acp-sidebar-retry-{}", first.status.harness_id),
        label: "Retry",
        icon: "refresh-cw",
        variant: ButtonVariant::Secondary,
        action_id: "update_harness",
        payload: json!({ "harness_id": first.status.harness_id }),
    });
    let dismiss_btn = dismiss_button(
        format!("acp-sidebar-dismiss-issue-{}", first.status.harness_id),
        json!({ "harness_id": first.status.harness_id }),
    );
    strip_card(vec![
        top_line(&title, tone, dismiss_btn),
        bottom_line(&subtitle, retry_btn),
    ])
}

fn render_succeeded_card(items: &[UpdateItem<'_>]) -> UiNode {
    let (title, subtitle) = if items.len() == 1 {
        let item = &items[0];
        let sub = item
            .status
            .installed_version
            .as_deref()
            .map(|v| format!("{} v{v}", item.label))
            .unwrap_or_else(|| item.label.to_owned());
        ("Updated".to_owned(), sub)
    } else {
        let names: Vec<&str> = items.iter().map(|i| i.label).collect();
        (format!("Updated {} CLIs", items.len()), names.join(", "))
    };
    strip_card(vec![boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            gap: Some(6),
            align: Some(Align::Center),
            ..NodeStyle::default()
        },
        vec![
            UiNode::StatusDot {
                tone: UiTone::Success,
                size: Some(6),
            },
            bold(&title, TextSize::Xs, UiTone::Success),
            text(&subtitle, TextSize::Xs, UiTone::Muted),
        ],
    )])
}

fn compact_outdated_button(items: &[UpdateItem<'_>]) -> UiNode {
    let (id, tooltip, action_id, payload) = if items.len() == 1 {
        let item = &items[0];
        (
            format!("acp-rail-upd-{}", item.status.harness_id),
            format!("Update {} ({})", item.label, version_arrow(item.status)),
            "update_harness",
            json!({ "harness_id": item.status.harness_id }),
        )
    } else {
        let names: Vec<&str> = items.iter().map(|i| i.label).collect();
        (
            "acp-rail-upd-all".to_owned(),
            format!("Update {} CLIs: {}", items.len(), names.join(", ")),
            "update_all_harnesses",
            json!({}),
        )
    };
    UiNode::ActionButton {
        id,
        label: None,
        icon: Some("arrow-up".to_owned()),
        tooltip: Some(tooltip),
        variant: ButtonVariant::Icon,
        service: UI_SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: action_id.to_owned(),
        payload,
        field_ids: Vec::new(),
        disabled: false,
        loading: false,
    }
}

fn compact_issue_button(items: &[UpdateItem<'_>]) -> UiNode {
    let first = &items[0];
    let tooltip = format!(
        "Retry {} update: {}",
        first.label,
        first.status.message.as_deref().unwrap_or("failed")
    );
    UiNode::ActionButton {
        id: format!("acp-rail-retry-{}", first.status.harness_id),
        label: None,
        icon: Some("alert-circle".to_owned()),
        tooltip: Some(tooltip),
        variant: ButtonVariant::Icon,
        service: UI_SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "update_harness".to_owned(),
        payload: json!({ "harness_id": first.status.harness_id }),
        field_ids: Vec::new(),
        disabled: false,
        loading: false,
    }
}

fn version_arrow(status: &AcpHarnessVersionStatus) -> String {
    match (
        status.installed_version.as_deref(),
        status.latest_version.as_deref(),
    ) {
        (Some(inst), Some(lat)) => format!("v{inst} → v{lat}"),
        (None, Some(lat)) => format!("v{lat} available"),
        _ => "Update available".to_owned(),
    }
}

fn top_line(title: &str, dot_tone: UiTone, dismiss_btn: UiNode) -> UiNode {
    let left = boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            gap: Some(6),
            align: Some(Align::Center),
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        vec![
            UiNode::StatusDot {
                tone: dot_tone,
                size: Some(6),
            },
            bold(title, TextSize::Xs, UiTone::Default),
        ],
    );
    boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            gap: Some(4),
            align: Some(Align::Center),
            justify: Some(Justify::Between),
            ..NodeStyle::default()
        },
        vec![left, dismiss_btn],
    )
}

fn bottom_line(subtitle: &str, primary_btn: UiNode) -> UiNode {
    boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            gap: Some(8),
            align: Some(Align::Center),
            justify: Some(Justify::Between),
            ..NodeStyle::default()
        },
        vec![
            boxed(
                NodeStyle {
                    flex_grow: Some(1),
                    ..NodeStyle::default()
                },
                vec![text(subtitle, TextSize::Xs, UiTone::Muted)],
            ),
            primary_btn,
        ],
    )
}

fn strip_card(children: Vec<UiNode>) -> UiNode {
    boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(6),
            padding_x: Some(10),
            padding_y: Some(8),
            bg: Some(SurfaceBg::Card),
            border: Some(BorderSide::All),
            radius: Some(8),
            ..NodeStyle::default()
        },
        children,
    )
}

struct StripBtn<'a> {
    id: String,
    label: &'a str,
    icon: &'a str,
    variant: ButtonVariant,
    action_id: &'a str,
    payload: Value,
}

fn strip_action_btn(spec: StripBtn<'_>) -> UiNode {
    UiNode::ActionButton {
        id: spec.id,
        label: Some(spec.label.to_owned()),
        icon: Some(spec.icon.to_owned()),
        tooltip: None,
        variant: spec.variant,
        service: UI_SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: spec.action_id.to_owned(),
        payload: spec.payload,
        field_ids: Vec::new(),
        disabled: false,
        loading: false,
    }
}

fn dismiss_button(id: String, payload: Value) -> UiNode {
    UiNode::ActionButton {
        id,
        label: None,
        icon: Some("x".to_owned()),
        tooltip: Some("Dismiss".to_owned()),
        variant: ButtonVariant::Ghost,
        service: UI_SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "dismiss_update".to_owned(),
        payload,
        field_ids: Vec::new(),
        disabled: false,
        loading: false,
    }
}

fn boxed(style: NodeStyle, children: Vec<UiNode>) -> UiNode {
    UiNode::Box { style, children }
}

fn text(value: impl Into<String>, size: TextSize, tone: UiTone) -> UiNode {
    UiNode::RichText {
        value: value.into(),
        size,
        tone,
        bold: false,
        mono: false,
        truncate: false,
        color: None,
        size_px: None,
        weight: None,
    }
}

fn bold(value: impl Into<String>, size: TextSize, tone: UiTone) -> UiNode {
    UiNode::RichText {
        value: value.into(),
        size,
        tone,
        bold: true,
        mono: false,
        truncate: false,
        color: None,
        size_px: None,
        weight: None,
    }
}

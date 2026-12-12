use nacho_contracts::ui::{
    Align, Axis, BorderSide, ButtonVariant, Justify, NodeStyle, SurfaceBg, TextSize, UiNode,
    UiTone,
};
use nacho_contracts::usage::{UsageLimitSnapshot, UsageLimitWindow};
use serde_json::json;

use crate::manifest::ID;
use crate::math::{PaceStatus, compute_window_metrics};
use crate::render::primitives::{badge, bold, boxed, card, hero_num, hrow, mono, text, vcol};

pub(crate) fn render_limits_tab(
    snapshots: &[UsageLimitSnapshot],
    now_ms: u64,
    has_refreshed: bool,
) -> UiNode {
    if snapshots.is_empty() {
        return empty_limits_state(has_refreshed);
    }
    let groups: Vec<UiNode> = snapshots
        .iter()
        .map(|snap| render_provider_group(snap, now_ms))
        .collect();
    vcol(20, groups)
}

fn empty_limits_state(has_refreshed: bool) -> UiNode {
    let message = if has_refreshed {
        "No connected harness reported active usage limits. Sign in to a supported CLI harness and click Refresh to fetch live quotas."
    } else {
        "Click Refresh to query live usage limits directly from your connected harnesses over their native protocols."
    };
    card(vec![
        hrow(
            10,
            Justify::Between,
            vec![
                vcol(
                    4,
                    vec![
                        bold("No quota limits loaded", TextSize::Base, UiTone::Default),
                        text(message, TextSize::Sm, UiTone::Muted),
                    ],
                ),
                UiNode::ActionButton {
                    id: "usage-empty-refresh".to_owned(),
                    label: Some("Refresh limits".to_owned()),
                    icon: Some("refresh-cw".to_owned()),
                    tooltip: None,
                    variant: ButtonVariant::Primary,
                    service: nacho_contracts::services::USAGE.to_owned(),
                    plugin_id: ID.to_owned(),
                    action_id: "refresh".to_owned(),
                    payload: json!({ "force": true }),
                    field_ids: Vec::new(),
                    disabled: false,
                },
            ],
        ),
    ])
}

fn render_provider_group(snap: &UsageLimitSnapshot, now_ms: u64) -> UiNode {
    let mut header_left = Vec::new();
    if let Some(icon) = snap.icon.as_deref().filter(|s| !s.trim().is_empty()) {
        header_left.push(UiNode::Icon {
            name: icon.to_owned(),
            size: Some(18),
            tone: UiTone::Default,
            color: None,
        });
    }
    header_left.push(bold(&snap.source_label, TextSize::Base, UiTone::Default));
    if let Some(plan) = snap.plan.as_deref().filter(|s| !s.trim().is_empty()) {
        header_left.push(badge(plan, UiTone::Muted));
    }
    let mut header_children = vec![hrow(8, Justify::Start, header_left)];
    if !snap.host_id.trim().is_empty() {
        header_children.push(mono(&snap.host_id, TextSize::Xs, UiTone::Muted));
    }
    let header = hrow(12, Justify::Between, header_children);

    let mut children = vec![header];
    if snap.windows.is_empty() {
        let detail = snap
            .detail
            .as_deref()
            .unwrap_or("No active rate-limit windows reported.");
        children.push(card(vec![text(detail, TextSize::Sm, UiTone::Muted)]));
    } else {
        let mut sorted = snap.windows.clone();
        sorted.sort_by(|a, b| a.kind.cmp(&b.kind).then_with(|| a.label.cmp(&b.label)));
        for win in &sorted {
            children.push(render_window_card(win, now_ms));
        }
    }
    vcol(10, children)
}

fn render_window_card(win: &UsageLimitWindow, now_ms: u64) -> UiNode {
    let metrics = compute_window_metrics(win, now_ms);
    let left = render_window_left(&win.label, &metrics);
    let right = render_window_right(win, &metrics);
    boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            justify: Some(Justify::Between),
            gap: Some(20),
            padding_x: Some(16),
            padding_y: Some(14),
            bg: Some(SurfaceBg::Card),
            border: Some(BorderSide::All),
            radius: Some(10),
            ..NodeStyle::default()
        },
        vec![left, right],
    )
}

fn render_window_left(label: &str, metrics: &crate::math::WindowMetrics) -> UiNode {
    let mut items = vec![
        text(label, TextSize::Xs, UiTone::Muted),
        hrow(
            8,
            Justify::Start,
            vec![
                hero_num(format!("{}%", metrics.remaining_pct), 22),
                text("left", TextSize::Sm, UiTone::Muted),
            ],
        ),
    ];
    if let Some(pace) = metrics.pace {
        items.push(text(pace.label(), TextSize::Xs, pace_label_tone(pace)));
    }
    boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(4),
            width: Some(180),
            ..NodeStyle::default()
        },
        items,
    )
}

fn render_window_right(win: &UsageLimitWindow, metrics: &crate::math::WindowMetrics) -> UiNode {
    let tone = pace_tone(metrics.remaining_pct, metrics.pace);
    let mut items = vec![UiNode::Progress {
        value: metrics.remaining_pct,
        max: 100,
        label: None,
        tone,
        compact: true,
        marker: metrics.time_left_pct,
        color: None,
    }];
    if let Some(reset) = metrics.reset_label.as_deref() {
        let used_rounded = win.used_percent.clamp(0.0, 100.0).round() as u32;
        items.push(hrow(
            8,
            Justify::Between,
            vec![
                mono(format!("{used_rounded}% used"), TextSize::Xs, UiTone::Muted),
                mono(format!("Resets in {reset}"), TextSize::Xs, UiTone::Muted),
            ],
        ));
    }
    boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(8),
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        items,
    )
}

fn pace_tone(remaining_pct: u32, pace: Option<PaceStatus>) -> UiTone {
    if remaining_pct <= 15 {
        UiTone::Danger
    } else if remaining_pct <= 35 || pace == Some(PaceStatus::Ahead) {
        UiTone::Warning
    } else {
        UiTone::Success
    }
}

fn pace_label_tone(pace: PaceStatus) -> UiTone {
    match pace {
        PaceStatus::Ahead => UiTone::Warning,
        PaceStatus::OnPace => UiTone::Muted,
        PaceStatus::UnderPace => UiTone::Success,
    }
}

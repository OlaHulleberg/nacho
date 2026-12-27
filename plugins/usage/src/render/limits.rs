use nacho_contracts::ui::{
    Align, Axis, BorderSide, ButtonVariant, Justify, NodeStyle, SurfaceBg, TextSize, UiNode, UiTone,
};
use nacho_contracts::usage::{UsageLimitSnapshot, UsageLimitWindow};
use serde_json::json;

use super::primitives::{
    badge, bold, boxed, card, heading, hero_num, hrow, icon, mono, section_header, text, vcol,
};
use super::{UsageRenderData, filters, provider_color};
use crate::manifest::ID;
use crate::math::{PaceStatus, WindowMetrics, compute_window_metrics, format_reset_countdown};

pub(crate) fn render_limits_tab(data: &UsageRenderData<'_>) -> UiNode {
    let mut sections = vec![limits_heading(data)];
    if let Some(msg) = &data.state.status_message {
        let tone = if data.state.status_is_error {
            UiTone::Danger
        } else {
            UiTone::Muted
        };
        sections.push(text(msg, TextSize::Sm, tone));
    }
    if data.snapshots.is_empty() {
        sections.push(empty_limits_state(data));
    }
    let mut providers: Vec<_> = data.snapshots.iter().collect();
    providers.sort_by_key(|snap| snap.windows.is_empty());
    sections.extend(providers.into_iter().map(|snap| provider_group(data, snap)));
    vcol(24, sections)
}

fn limits_heading(data: &UsageRenderData<'_>) -> UiNode {
    let refreshing = data.state.is_refreshing(data.now_ms);
    let mut right = vec![filters(data)];
    if refreshing {
        right.push(text("Refreshing…", TextSize::Xs, UiTone::Muted));
    } else if let Some(at) = data
        .state
        .refreshed_at_ms
        .filter(|_| data.state.status_message.is_none())
    {
        let age = data.now_ms.saturating_sub(at);
        let label = if age < 60_000 {
            "Checked just now".to_owned()
        } else {
            format!("Checked {} ago", format_reset_countdown(age))
        };
        right.push(text(label, TextSize::Xs, UiTone::Muted));
    }
    if !data.snapshots.is_empty() {
        right.push(UiNode::ActionButton {
            hold_menu: Vec::new(),
            id: "usage-refresh".to_owned(),
            label: None,
            icon: Some("refresh-cw".to_owned()),
            tooltip: Some("Refresh limits".to_owned()),
            variant: ButtonVariant::Icon,
            service: nacho_contracts::services::USAGE.to_owned(),
            plugin_id: ID.to_owned(),
            action_id: "refresh".to_owned(),
            payload: json!({ "force": true, "defer": true }),
            field_ids: Vec::new(),
            disabled: refreshing,
            loading: refreshing,
        });
    }
    let mut sections = vec![section_header(
        heading("Rate limits", 28),
        UiNode::Row {
            gap: 8,
            children: right,
        },
    )];
    if data
        .snapshots
        .iter()
        .flat_map(|s| &s.windows)
        .any(|w| w.resets_at_ms.is_some() && w.window_duration_mins.is_some_and(|m| m > 0))
    {
        sections.push(hrow(
            18,
            Justify::Start,
            vec![key("▬", "Quota remaining"), key("┃", "Time remaining")],
        ));
    }
    vcol(9, sections)
}

fn key(mark: &str, label: &str) -> UiNode {
    hrow(
        6,
        Justify::Start,
        vec![
            text(mark, TextSize::Sm, UiTone::Default),
            text(label, TextSize::Xs, UiTone::Muted),
        ],
    )
}

fn empty_limits_state(data: &UsageRenderData<'_>) -> UiNode {
    let refreshing = data.state.is_refreshing(data.now_ms);
    let filtered = data.state.provider_filter.is_some() || data.state.env_filter.is_some();
    let (title, message) = if data.state.status_is_error {
        (
            "Limits unavailable",
            "Check your connection and refresh to try again.",
        )
    } else if filtered {
        ("No matching limits", "Try another environment or provider.")
    } else if data.state.refreshed_at_ms.is_some() {
        (
            "No limits reported",
            "Sign in to a supported provider or harness, then refresh to check again.",
        )
    } else if refreshing {
        (
            "Check your available quota",
            "Refreshing limits in the background…",
        )
    } else {
        (
            "Check your available quota",
            "Refresh to read limits from connected providers and harnesses.",
        )
    };
    card(vec![
        heading(title, 22),
        text(message, TextSize::Sm, UiTone::Muted),
        hrow(
            8,
            Justify::Start,
            vec![UiNode::ActionButton {
                hold_menu: Vec::new(),
                id: "usage-empty-refresh".to_owned(),
                label: Some("Refresh limits".to_owned()),
                icon: Some("refresh-cw".to_owned()),
                tooltip: None,
                variant: ButtonVariant::Primary,
                service: nacho_contracts::services::USAGE.to_owned(),
                plugin_id: ID.to_owned(),
                action_id: "refresh".to_owned(),
                payload: json!({ "force": true, "defer": true }),
                field_ids: Vec::new(),
                disabled: refreshing,
                loading: refreshing,
            }],
        ),
    ])
}

fn provider_group(data: &UsageRenderData<'_>, snap: &UsageLimitSnapshot) -> UiNode {
    let mut parts = vec![provider_header(snap, data.env_options.len() > 1)];
    if snap.windows.is_empty() {
        let detail = snap
            .detail
            .as_deref()
            .unwrap_or("No active limits reported");
        parts.push(text(detail, TextSize::Sm, UiTone::Muted));
    } else {
        let color = provider_color(data, &snap.source_id);
        let mut windows: Vec<_> = snap.windows.iter().collect();
        windows.sort_by_key(|w| (w.kind, &w.label));
        let rows = windows
            .into_iter()
            .enumerate()
            .map(|(i, win)| window_row(win, data.now_ms, color, i > 0))
            .collect();
        parts.push(boxed(
            NodeStyle {
                axis: Axis::Vertical,
                bg: Some(SurfaceBg::Card),
                radius: Some(12),
                ..NodeStyle::default()
            },
            rows,
        ));
    }
    vcol(10, parts)
}

fn provider_header(snap: &UsageLimitSnapshot, show_host: bool) -> UiNode {
    let mut name = Vec::new();
    if let Some(svg) = snap.icon.as_deref().filter(|s| !s.trim().is_empty()) {
        name.push(icon(svg, 20, UiTone::Default));
    }
    name.push(bold(&snap.source_label, TextSize::Base, UiTone::Default));
    if let Some(plan) = snap.plan.as_deref().filter(|s| !s.trim().is_empty()) {
        name.push(badge(plan, UiTone::Muted));
    }
    if show_host && !snap.host_id.trim().is_empty() {
        name.push(mono(&snap.host_id, TextSize::Xs, UiTone::Muted));
    }
    let mut line = vec![hrow(8, Justify::Start, name)];
    if let Some(count) = snap.banked_resets {
        let noun = if count == 1 { "reset" } else { "resets" };
        let tone = if count == 0 {
            UiTone::Muted
        } else {
            UiTone::Accent
        };
        line.push(hrow(
            6,
            Justify::End,
            vec![
                icon("rotate-ccw", 13, tone),
                text(format!("{count} banked {noun}"), TextSize::Xs, tone),
            ],
        ));
    }
    hrow(8, Justify::Between, line)
}

fn window_row(win: &UsageLimitWindow, now_ms: u64, color: &str, divider: bool) -> UiNode {
    let metrics = compute_window_metrics(win, now_ms);
    let amount = hrow(
        7,
        Justify::Start,
        vec![
            hero_num(format!("{}%", metrics.remaining_pct), 26),
            text("left", TextSize::Sm, UiTone::Muted),
        ],
    );
    let label = boxed(
        NodeStyle {
            axis: Axis::Vertical,
            width: Some(112),
            gap: Some(2),
            ..NodeStyle::default()
        },
        vec![text(&win.label, TextSize::Sm, UiTone::Default), amount],
    );
    boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            gap: Some(12),
            padding_x: Some(20),
            padding_y: Some(14),
            border: divider.then_some(BorderSide::Top),
            ..NodeStyle::default()
        },
        vec![label, quota_bar(&metrics, color)],
    )
}

fn quota_bar(metrics: &WindowMetrics, color: &str) -> UiNode {
    let tone = if metrics.remaining_pct <= 15 {
        UiTone::Danger
    } else if metrics.remaining_pct <= 35 || metrics.pace == Some(PaceStatus::Ahead) {
        UiTone::Warning
    } else {
        UiTone::Default
    };
    let mut items = vec![UiNode::Progress {
        value: metrics.remaining_pct,
        max: 100,
        label: None,
        tone,
        compact: true,
        marker: metrics.time_left_pct,
        color: (tone == UiTone::Default).then(|| color.to_owned()),
    }];
    if let Some(reset) = metrics.reset_label.as_deref() {
        let mut details = Vec::new();
        if let Some(pace) = metrics.pace {
            let tone = match pace {
                PaceStatus::Ahead => UiTone::Warning,
                PaceStatus::OnPace => UiTone::Muted,
                PaceStatus::UnderPace => UiTone::Success,
            };
            details.push(text(pace.label(), TextSize::Xs, tone));
        }
        let countdown = if reset == "now" {
            "Resets now".to_owned()
        } else {
            format!("Resets in {reset}")
        };
        details.push(hrow(
            6,
            Justify::End,
            vec![
                icon("clock", 12, UiTone::Muted),
                text(countdown, TextSize::Xs, UiTone::Muted),
            ],
        ));
        items.push(hrow(6, Justify::Between, details));
    }
    boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(9),
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        items,
    )
}

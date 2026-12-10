use nacho_contracts::sandbox::{ListSandboxesRes, LoadBalanceStrategy};
use nacho_contracts::ui::{
    Align, Axis, BorderSide, ButtonVariant, Justify, NodeStyle, SurfaceBg, TextSize, UiNode, UiTone,
};
use serde_json::json;

use crate::manifest::{ID, UI_SERVICE};
use crate::model::{ComputeRow, ComputeView};
use crate::state::ComputeUiState;
use crate::ui::{agents, hero};
use crate::ui::primitives::{
    Btn, SegItem, badge, bold, boxed, hairline_row, hrow, icon_badge, segmented, text, vcol,
};

const IDLE_STEPS: [(u64, &str); 3] = [(300, "5m"), (600, "10m"), (1800, "30m")];
const CAP_STEPS: [u8; 3] = [80, 90, 95];

pub(crate) fn render_page(view: &ComputeView, ui_state: &ComputeUiState) -> UiNode {
    let mut children = vec![header_row()];
    if let Some(msg) = &ui_state.banner {
        children.push(banner_bar(msg));
    }
    if let Some(card) = hero::render(view) {
        children.push(card);
    }
    if let Some(section) = agents::render(view, ui_state) {
        children.push(section);
    }
    if view.engine.is_none()
        && let Some(section) = agents::standalone_providers_section(view, ui_state)
    {
        children.push(section);
    }
    if !view.rows.is_empty() {
        children.push(compute_hosts_section(view));
    }
    if view.sandboxes.is_some() || view.acp.is_some() {
        children.push(defaults_section(view));
    }
    if view.is_empty() {
        children.push(empty_state());
    }
    vcol(24, children)
}

fn header_row() -> UiNode {
    let title = boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(4),
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        vec![
            bold("Agents", TextSize::Lg, UiTone::Default),
            text(
                "Who does the work, what it thinks with, and where it runs.",
                TextSize::Sm,
                UiTone::Muted,
            ),
        ],
    );
    let check = Btn::ui("compute-check-all", "check_all")
        .label("Check all")
        .icon("refresh-cw")
        .variant(ButtonVariant::Ghost)
        .build();
    hrow(12, Justify::Between, vec![title, check])
}

fn banner_bar(message: &str) -> UiNode {
    let dismiss = Btn::ui("compute-dismiss-banner", "dismiss_banner")
        .icon("x")
        .variant(ButtonVariant::Ghost)
        .build();
    boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            justify: Some(Justify::Between),
            gap: Some(10),
            padding_x: Some(12),
            padding_y: Some(8),
            bg: Some(SurfaceBg::Card),
            border: Some(BorderSide::All),
            radius: Some(8),
            ..NodeStyle::default()
        },
        vec![text(message, TextSize::Xs, UiTone::Muted), dismiss],
    )
}

fn compute_hosts_section(view: &ComputeView) -> UiNode {
    let count = format!("{} of {} connected", view.connected_count(), view.rows.len());
    let head = boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            justify: Some(Justify::Between),
            padding_y: Some(6),
            border: Some(BorderSide::Bottom),
            ..NodeStyle::default()
        },
        vec![
            bold("Compute & hosts", TextSize::Sm, UiTone::Default),
            text(count, TextSize::Xs, UiTone::Muted),
        ],
    );
    let mut items = vec![head];
    for row in &view.rows {
        items.push(compute_host_row(row));
    }
    vcol(0, items)
}

fn compute_host_row(row: &ComputeRow) -> UiNode {
    let mut title_parts = vec![bold(&row.label, TextSize::Sm, UiTone::Default)];
    for cap in &row.capabilities {
        title_parts.push(badge(*cap, UiTone::Muted));
    }
    let identity = hrow(
        10,
        Justify::Start,
        vec![
            UiNode::StatusDot {
                tone: row.tone,
                size: Some(7),
            },
            icon_badge(&row.icon, row.connected),
            boxed(
                NodeStyle {
                    axis: Axis::Vertical,
                    gap: Some(2),
                    flex_grow: Some(1),
                    ..NodeStyle::default()
                },
                vec![
                    hrow(6, Justify::Start, title_parts),
                    text(&row.subtitle, TextSize::Xs, UiTone::Muted),
                ],
            ),
        ],
    );
    let mut right = Vec::new();
    if let Some(meter) = provider_meter(row) {
        right.push(meter);
    }
    if row.has_config() {
        let btn_label = if row.connected { "Configure" } else { "Connect" };
        let btn_variant = if row.connected {
            ButtonVariant::Ghost
        } else {
            ButtonVariant::Secondary
        };
        right.push(
            Btn::ui(format!("compute-open-{}", row.key), "open_provider")
                .label(btn_label)
                .variant(btn_variant)
                .payload(json!({ "key": row.key }))
                .build(),
        );
    }
    hairline_row(vec![
        boxed(
            NodeStyle {
                axis: Axis::Horizontal,
                flex_grow: Some(1),
                ..NodeStyle::default()
            },
            vec![identity],
        ),
        hrow(14, Justify::End, right),
    ])
}

fn provider_meter(row: &ComputeRow) -> Option<UiNode> {
    if let Some(pct) = row.quota_pct {
        let left = row
            .quota_left_label
            .clone()
            .unwrap_or_else(|| format!("{pct}% left"));
        let right = row.quota_right_label.clone().unwrap_or_default();
        return Some(boxed(
            NodeStyle {
                axis: Axis::Vertical,
                width: Some(150),
                gap: Some(5),
                ..NodeStyle::default()
            },
            vec![
                hrow(
                    8,
                    Justify::Between,
                    vec![
                        text(left, TextSize::Xs, UiTone::Muted),
                        text(right, TextSize::Xs, UiTone::Muted),
                    ],
                ),
                UiNode::Progress {
                    value: u32::from(pct),
                    max: 100,
                    label: None,
                    tone: row.tone,
                    compact: true,
                },
            ],
        ));
    }
    row.quota_right_label
        .as_ref()
        .map(|lbl| text(lbl, TextSize::Xs, UiTone::Muted))
}

fn defaults_section(view: &ComputeView) -> UiNode {
    let head = boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            padding_y: Some(6),
            border: Some(BorderSide::Bottom),
            ..NodeStyle::default()
        },
        vec![bold("Defaults", TextSize::Sm, UiTone::Default)],
    );
    let mut rows = vec![head];
    if let Some(acp) = &view.acp {
        rows.push(idle_sleep_row(acp.idle_timeout_secs));
    }
    if let Some(sb) = &view.sandboxes {
        rows.push(budget_cap_row(sb));
        rows.push(overage_row(sb));
        if sb.providers.len() > 1 {
            rows.push(routing_row(sb));
        }
    }
    vcol(0, rows)
}

fn idle_sleep_row(current_secs: u64) -> UiNode {
    let items: Vec<SegItem> = IDLE_STEPS
        .iter()
        .map(|(secs, lbl)| {
            SegItem::ui(
                format!("compute-idle-{secs}"),
                *lbl,
                current_secs == *secs,
                "set_idle_timeout",
                json!({ "idle_timeout_secs": secs }),
            )
        })
        .collect();
    hairline_row(vec![
        bold("Idle sleep", TextSize::Sm, UiTone::Default),
        segmented(items),
    ])
}

fn budget_cap_row(sb: &ListSandboxesRes) -> UiNode {
    let uniform_cap = uniform_value(sb.providers.iter().map(|p| p.budget.safety_margin_pct));
    let cap_items: Vec<SegItem> = CAP_STEPS
        .iter()
        .map(|cap| {
            SegItem::ui(
                format!("compute-cap-{cap}"),
                format!("{cap}%"),
                uniform_cap == Some(*cap),
                "set_budget_cap",
                json!({ "safety_margin_pct": cap }),
            )
        })
        .collect();
    hairline_row(vec![
        bold("Budget cap", TextSize::Sm, UiTone::Default),
        segmented(cap_items),
    ])
}

fn overage_row(sb: &ListSandboxesRes) -> UiNode {
    let allow = uniform_value(sb.providers.iter().map(|p| p.budget.allow_overage))
        .unwrap_or(false);
    hairline_row(vec![
        vcol(
            2,
            vec![
                bold("Allow overage", TextSize::Sm, UiTone::Default),
                text(
                    "Keep running past included plan quota",
                    TextSize::Xs,
                    UiTone::Muted,
                ),
            ],
        ),
        UiNode::ToggleSwitch {
            id: "compute-overage-toggle".to_owned(),
            label: None,
            checked: allow,
            service: UI_SERVICE.to_owned(),
            plugin_id: ID.to_owned(),
            action_id: "set_overage".to_owned(),
            payload: json!({ "allow_overage": !allow }),
        },
    ])
}

fn routing_row(sb: &ListSandboxesRes) -> UiNode {
    let is_auto = sb.strategy != LoadBalanceStrategy::Manual;
    let mut items = vec![SegItem::ui(
        "compute-route-auto",
        "Auto",
        is_auto,
        "set_routing",
        json!({ "mode": "auto" }),
    )];
    for p in &sb.providers {
        let active = !is_auto && sb.pinned_provider_id.as_deref() == Some(p.provider.id.as_str());
        items.push(SegItem::ui(
            format!("compute-route-{}", p.provider.id),
            &p.provider.label,
            active,
            "set_routing",
            json!({ "mode": "manual", "provider_id": p.provider.id }),
        ));
    }
    hairline_row(vec![
        bold("Sandbox routing", TextSize::Sm, UiTone::Default),
        segmented(items),
    ])
}

fn empty_state() -> UiNode {
    UiNode::Card {
        title: Some("No agent or compute plugins active".to_owned()),
        tone: UiTone::Muted,
        children: vec![text(
            "Enable a model provider, agent engine, runtime, or sandbox plugin in Plugins to get started.",
            TextSize::Sm,
            UiTone::Muted,
        )],
    }
}

fn uniform_value<T: PartialEq>(mut iter: impl Iterator<Item = T>) -> Option<T> {
    let first = iter.next()?;
    for item in iter {
        if item != first {
            return None;
        }
    }
    Some(first)
}

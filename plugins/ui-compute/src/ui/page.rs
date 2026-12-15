use nacho_contracts::runtime::RuntimeReadiness;
use nacho_contracts::sandbox::{ListSandboxesRes, LoadBalanceStrategy};
use nacho_contracts::ui::{
    ActionMatch, Align, Axis, BorderSide, ButtonVariant, ExitKind, ExitMotion, Justify, NodeStyle,
    SurfaceBg, TextSize, UiNode, UiTone,
};
use serde_json::json;

use crate::manifest::{ID, UI_SERVICE};
use crate::model::{ComputeRow, ComputeView};
use crate::state::ComputeUiState;
use crate::ui::primitives::{
    Btn, SegItem, badge, bold, bold_truncated, boxed, hairline_row, hrow, icon_badge, segmented,
    text, text_truncated, vcol,
};
use crate::ui::{agents, spend_limit};

const IDLE_STEPS: [(u64, &str); 4] = [(60, "1m"), (300, "5m"), (600, "10m"), (1800, "30m")];

pub(crate) fn render_page(view: &ComputeView, ui_state: &ComputeUiState) -> UiNode {
    let mut children = vec![header_row(view)];
    if let Some(msg) = &ui_state.banner {
        children.push(banner_bar(msg));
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
        children.push(defaults_section(view, ui_state));
    }
    if view.is_empty() {
        children.push(empty_state());
    }
    vcol(24, children)
}

fn header_row(view: &ComputeView) -> UiNode {
    let title = boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(4),
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        vec![
            boxed(
                NodeStyle {
                    font_family: Some(nacho_contracts::ui::FontFamily::Serif),
                    ..Default::default()
                },
                vec![text("Agents", TextSize::Xl, UiTone::Default)],
            ),
            text(
                format!(
                    "{} ready · {} discovered",
                    view.ready_agent_count(),
                    view.agent_count()
                ),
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
    let mut items = vec![title];
    if view.active_host_ready()
        && view
            .acp
            .as_ref()
            .is_some_and(|a| a.harnesses.iter().any(|h| h.update.is_some()))
    {
        items.push(
            Btn::ui("agents-check-updates", "check_cli_updates")
                .label("Check updates")
                .variant(ButtonVariant::Ghost)
                .build(),
        );
    }
    items.push(check);
    hrow(8, Justify::Between, items)
}

fn banner_bar(message: &str) -> UiNode {
    let dismiss = Btn::ui("compute-dismiss-banner", "dismiss_banner")
        .icon("x")
        .variant(ButtonVariant::Ghost)
        .build();
    boxed(
        NodeStyle {
            key: Some("compute-status-banner".to_owned()),
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            justify: Some(Justify::Between),
            gap: Some(10),
            padding_x: Some(12),
            padding_y: Some(8),
            bg: Some(SurfaceBg::Card),
            border: Some(BorderSide::All),
            radius: Some(8),
            exit: Some(Box::new(ExitMotion {
                kind: ExitKind::SlideUp,
                duration_ms: 180,
                collapse: true,
                on: vec![ActionMatch {
                    service: UI_SERVICE.to_owned(),
                    action_id: "dismiss_banner".to_owned(),
                }],
            })),
            ..NodeStyle::default()
        },
        vec![text(message, TextSize::Xs, UiTone::Muted), dismiss],
    )
}

fn compute_hosts_section(view: &ComputeView) -> UiNode {
    let connected = view.connected_count();
    let active = view.active_count();
    let total = view.rows.len();
    let count = if active == connected {
        format!("{connected} of {total} connected")
    } else {
        format!("{active} active · {connected} of {total} connected")
    };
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
    let mut title_parts = vec![bold_truncated(&row.label, TextSize::Sm, UiTone::Default)];
    for cap in &row.capabilities {
        title_parts.push(badge(*cap, UiTone::Muted));
    }
    if row
        .runtime
        .as_ref()
        .and_then(|rt| rt.inventory.as_ref())
        .is_some_and(|inv| inv.update_available)
    {
        title_parts.push(badge("Update available", UiTone::Warning));
    }
    let identity = boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            gap: Some(10),
            align: Some(Align::Center),
            justify: Some(Justify::Start),
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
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
                    text_truncated(&row.subtitle, TextSize::Xs, UiTone::Muted),
                ],
            ),
        ],
    );
    hairline_row(vec![identity, compute_host_trailing(row)])
}

fn compute_host_trailing(row: &ComputeRow) -> UiNode {
    let mut right = Vec::new();
    if let Some(meter) = provider_meter(row) {
        right.push(meter);
    }
    if let Some(rt) = row
        .runtime
        .as_ref()
        .filter(|rt| rt.readiness == RuntimeReadiness::SettingUp)
    {
        let label = rt
            .status_detail
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Updating...".to_owned());
        right.push(UiNode::Spinner {
            size: Some(14),
            label: Some(label),
        });
        return hrow(12, Justify::End, right);
    }
    let saved = row
        .acp_host
        .as_ref()
        .is_some_and(|h| h.readiness == nacho_contracts::acp_remote::AcpHostReadiness::Ready);
    if row.connected || saved {
        if row.has_config() {
            right.push(
                Btn::ui(format!("compute-open-{}", row.key), "open_provider")
                    .label(if row.connected {
                        "Configure"
                    } else {
                        "Edit host"
                    })
                    .variant(ButtonVariant::Ghost)
                    .payload(json!({ "key": row.key }))
                    .build(),
            );
        }
        right.push(UiNode::ToggleSwitch {
            id: format!("compute-toggle-{}", row.key),
            label: None,
            checked: row.enabled,
            service: UI_SERVICE.to_owned(),
            plugin_id: ID.to_owned(),
            action_id: "toggle_compute_enabled".to_owned(),
            payload: json!({ "key": row.key, "enabled": !row.enabled }),
        });
    } else if row.has_config() {
        right.push(
            Btn::ui(format!("compute-open-{}", row.key), "open_provider")
                .label("Connect")
                .variant(ButtonVariant::Secondary)
                .payload(json!({ "key": row.key }))
                .build(),
        );
    }
    hrow(12, Justify::End, right)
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
                    marker: None,
                    color: None,
                },
            ],
        ));
    }
    row.quota_right_label
        .as_ref()
        .map(|lbl| text(lbl, TextSize::Xs, UiTone::Muted))
}

fn defaults_section(view: &ComputeView, ui_state: &ComputeUiState) -> UiNode {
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
        rows.push(spend_limit::render(sb, ui_state));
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

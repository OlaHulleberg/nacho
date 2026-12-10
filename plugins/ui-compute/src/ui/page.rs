use nacho_contracts::acp_remote::{AcpAuthState, AcpHarnessProfile, ListAcpRemoteRes};
use nacho_contracts::sandbox::{ListSandboxesRes, LoadBalanceStrategy};
use nacho_contracts::ui::{
    Align, Axis, BorderSide, ButtonVariant, Justify, NodeStyle, SurfaceBg, TextSize, UiNode, UiTone,
};
use serde_json::json;

use crate::manifest::{ID, UI_SERVICE};
use crate::model::{ComputeRow, ComputeView};
use crate::state::ComputeUiState;
use crate::ui::primitives::{
    Btn, SegItem, bold, boxed, hairline_row, hrow, icon_badge, segmented, text, vcol,
};

const IDLE_STEPS: [(u64, &str); 3] = [(300, "5m"), (600, "10m"), (1800, "30m")];
const CAP_STEPS: [u8; 3] = [80, 90, 95];

pub(crate) fn render_page(view: &ComputeView, ui_state: &ComputeUiState) -> UiNode {
    let mut children = vec![header_row()];
    if let Some(msg) = &ui_state.banner {
        children.push(banner_bar(msg));
    }
    if !view.rows.is_empty() {
        children.push(providers_section(view));
    }
    if let Some(acp) = &view.acp {
        children.push(harnesses_section(view, acp));
    }
    if view.sandboxes.is_some() || view.acp.is_some() {
        children.push(defaults_section(view));
    }
    if view.rows.is_empty() && view.acp.is_none() {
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
            bold("Compute & agents", TextSize::Lg, UiTone::Default),
            text(
                "Where heavy commands run, and which CLI agents can think there.",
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

fn providers_section(view: &ComputeView) -> UiNode {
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
            bold("Compute providers", TextSize::Sm, UiTone::Default),
            text(count, TextSize::Xs, UiTone::Muted),
        ],
    );
    let mut items = vec![head];
    for row in &view.rows {
        items.push(provider_row(row));
    }
    vcol(0, items)
}

fn provider_row(row: &ComputeRow) -> UiNode {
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
                    bold(&row.label, TextSize::Sm, UiTone::Default),
                    text(&row.subtitle, TextSize::Xs, UiTone::Muted),
                ],
            ),
        ],
    );
    let mut right = Vec::new();
    if let Some(meter) = provider_meter(row) {
        right.push(meter);
    }
    let btn_label = if row.connected { "Configure" } else { "Connect" };
    let btn_variant = if row.connected {
        ButtonVariant::Ghost
    } else {
        ButtonVariant::Primary
    };
    right.push(
        Btn::ui(format!("compute-open-{}", row.key), "open_provider")
            .label(btn_label)
            .variant(btn_variant)
            .payload(json!({ "key": row.key }))
            .build(),
    );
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

fn harnesses_section(view: &ComputeView, acp: &ListAcpRemoteRes) -> UiNode {
    let host_items: Vec<SegItem> = acp
        .hosts
        .iter()
        .map(|h| {
            SegItem::ui(
                format!("compute-host-{}", h.id),
                &h.label,
                h.id == acp.active_host_id,
                "select_host",
                json!({ "host_id": h.id }),
            )
        })
        .collect();
    let mut head_right = Vec::new();
    if !host_items.is_empty() {
        head_right.push(text("Runs on", TextSize::Xs, UiTone::Muted));
        head_right.push(segmented(host_items));
    }
    let head = boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            justify: Some(Justify::Between),
            padding_y: Some(8),
            border: Some(BorderSide::Bottom),
            ..NodeStyle::default()
        },
        vec![
            bold("Remote harnesses", TextSize::Sm, UiTone::Default),
            hrow(8, Justify::End, head_right),
        ],
    );
    let mut rows = vec![head];
    let host_ready = view.active_host_ready();
    if !host_ready {
        rows.push(host_setup_hint());
    }
    for harness in &acp.harnesses {
        rows.push(harness_row(view, harness, host_ready));
    }
    vcol(0, rows)
}

fn host_setup_hint() -> UiNode {
    boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            gap: Some(8),
            padding_y: Some(10),
            border: Some(BorderSide::Bottom),
            ..NodeStyle::default()
        },
        vec![
            UiNode::Icon {
                name: "info".to_owned(),
                size: Some(13),
                tone: UiTone::Muted,
                color: None,
            },
            text(
                "Connect an agent host above to sign in and run remote harnesses.",
                TextSize::Xs,
                UiTone::Muted,
            ),
        ],
    )
}

fn harness_row(view: &ComputeView, harness: &AcpHarnessProfile, host_ready: bool) -> UiNode {
    let auth = view.auth_for(&harness.id);
    let signed_in = auth.is_some_and(|st| st.state == AcpAuthState::SignedIn);
    let dot_tone = if signed_in {
        UiTone::Success
    } else if auth.is_some_and(|st| st.state == AcpAuthState::Error) {
        UiTone::Danger
    } else {
        UiTone::Muted
    };
    let subtitle = auth.and_then(|st| st.identity.clone().or_else(|| st.detail.clone()));
    let mut label_col = vec![bold(&harness.label, TextSize::Sm, UiTone::Default)];
    if let Some(sub) = subtitle {
        label_col.push(text(sub, TextSize::Xs, UiTone::Muted));
    }
    let icon_name = harness.icon.as_deref().unwrap_or("terminal");
    let left = hrow(
        10,
        Justify::Start,
        vec![
            UiNode::StatusDot {
                tone: dot_tone,
                size: Some(7),
            },
            icon_badge(icon_name, true),
            vcol(2, label_col),
        ],
    );
    let auth_btn = harness_auth_button(harness, signed_in, host_ready);
    let picker = hrow(
        8,
        Justify::End,
        vec![
            text("In picker", TextSize::Xs, UiTone::Muted),
            UiNode::ToggleSwitch {
                id: format!("compute-picker-{}", harness.id),
                label: None,
                checked: harness.enabled,
                service: UI_SERVICE.to_owned(),
                plugin_id: ID.to_owned(),
                action_id: "toggle_harness".to_owned(),
                payload: json!({
                    "harness_id": harness.id,
                    "enabled": !harness.enabled,
                }),
            },
        ],
    );
    hairline_row(vec![left, hrow(14, Justify::End, vec![auth_btn, picker])])
}

fn harness_auth_button(harness: &AcpHarnessProfile, signed_in: bool, host_ready: bool) -> UiNode {
    if signed_in {
        Btn::ui(format!("compute-auth-{}", harness.id), "open_harness_auth")
            .label("Signed in")
            .icon("check")
            .variant(ButtonVariant::Ghost)
            .payload(json!({ "harness_id": harness.id }))
            .build()
    } else {
        let mut btn = Btn::ui(format!("compute-auth-{}", harness.id), "open_harness_auth")
            .label("Sign in")
            .variant(ButtonVariant::Secondary)
            .disabled(!host_ready || harness.auth.is_none())
            .payload(json!({ "harness_id": harness.id }));
        if !host_ready {
            btn = btn.tooltip("Connect an active agent host first");
        }
        btn.build()
    }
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
        title: Some("No compute plugins active".to_owned()),
        tone: UiTone::Muted,
        children: vec![text(
            "Enable a sandbox or remote agent plugin in Plugins to configure remote compute.",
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

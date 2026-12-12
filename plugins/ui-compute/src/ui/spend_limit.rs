use nacho_contracts::sandbox::ListSandboxesRes;
use nacho_contracts::ui::{
    Axis, BorderSide, ButtonVariant, Justify, NodeStyle, TextSize, UiNode, UiTone,
};
use serde_json::json;

use crate::state::ComputeUiState;
use crate::ui::primitives::{
    Btn, SegItem, bold, boxed, hrow, input_with_action, segmented, text, vcol,
};

const PCT_STOPS: [u8; 6] = [0, 25, 50, 75, 90, 100];
const OVERAGE_PRESETS_CENTS: [(u64, &str); 3] = [(500, "+$5"), (1500, "+$15"), (5000, "+$50")];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SpendMode {
    Included,
    OverageCap(u64),
    Unlimited,
}

pub(crate) fn render(sb: &ListSandboxesRes, ui_state: &ComputeUiState) -> UiNode {
    let mode = current_mode(sb);
    let pct = uniform_u8(sb.providers.iter().map(|p| p.budget.safety_margin_pct)).unwrap_or(90);
    let label_col = boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(2),
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        vec![
            bold("Compute spend limit", TextSize::Sm, UiTone::Default),
            text(mode_summary(mode, pct), TextSize::Xs, UiTone::Muted),
        ],
    );
    let top = hrow(12, Justify::Between, vec![label_col, segmented(mode_items(mode))]);
    let mut stack = vec![top];
    match mode {
        SpendMode::Included => stack.push(included_range_control(pct)),
        SpendMode::OverageCap(cents) => {
            stack.push(overage_cap_controls(cents, ui_state.custom_overage_cap));
        }
        SpendMode::Unlimited => {}
    }
    boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(12),
            padding_y: Some(14),
            border: Some(BorderSide::Bottom),
            ..NodeStyle::default()
        },
        stack,
    )
}

fn current_mode(sb: &ListSandboxesRes) -> SpendMode {
    let allow = uniform_bool(sb.providers.iter().map(|p| p.budget.allow_overage)).unwrap_or(false);
    if !allow {
        return SpendMode::Included;
    }
    match uniform_opt_u64(sb.providers.iter().map(|p| p.budget.max_overage_cents)) {
        Some(Some(cents)) => SpendMode::OverageCap(cents),
        _ => SpendMode::Unlimited,
    }
}

fn mode_items(mode: SpendMode) -> Vec<SegItem> {
    vec![
        SegItem::ui(
            "compute-mode-included",
            "Included",
            matches!(mode, SpendMode::Included),
            "set_spend_mode",
            json!({ "mode": "included" }),
        ),
        SegItem::ui(
            "compute-mode-overage",
            "+ Overage",
            matches!(mode, SpendMode::OverageCap(_)),
            "set_spend_mode",
            json!({ "mode": "overage" }),
        ),
        SegItem::ui(
            "compute-mode-unlimited",
            "Unlimited",
            matches!(mode, SpendMode::Unlimited),
            "set_spend_mode",
            json!({ "mode": "unlimited" }),
        ),
    ]
}

fn mode_summary(mode: SpendMode, pct: u8) -> String {
    match mode {
        SpendMode::Included if pct == 0 => {
            "Cloud sandboxes paused at 0% · $0 extra (not AI spend)".to_owned()
        }
        SpendMode::Included if pct == 100 => {
            "Uses up to 100% of included compute · $0 extra (not AI spend)".to_owned()
        }
        SpendMode::Included => {
            format!("Stops sandboxes at {pct}% of included compute (not AI spend)")
        }
        SpendMode::OverageCap(cents) => {
            format!("Included compute + up to {}/mo extra (not AI spend)", format_usd(cents))
        }
        SpendMode::Unlimited => {
            "No cap · keeps running past included compute (not AI spend)".to_owned()
        }
    }
}

fn included_range_control(pct: u8) -> UiNode {
    let clamped = pct.min(100);
    let dec = Btn::ui("compute-pct-dec", "set_budget_cap")
        .label("−")
        .variant(ButtonVariant::Secondary)
        .disabled(clamped == 0)
        .payload(json!({ "safety_margin_pct": clamped.saturating_sub(5) }))
        .build();
    let inc = Btn::ui("compute-pct-inc", "set_budget_cap")
        .label("+")
        .variant(ButtonVariant::Secondary)
        .disabled(clamped >= 100)
        .payload(json!({ "safety_margin_pct": (clamped + 5).min(100) }))
        .build();
    let track = boxed(
        NodeStyle {
            axis: Axis::Vertical,
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        vec![UiNode::Progress {
            value: u32::from(clamped),
            max: 100,
            label: None,
            tone: if clamped == 0 {
                UiTone::Muted
            } else {
                UiTone::Accent
            },
            compact: true,
            marker: None,
            color: None,
        }],
    );
    let bar = hrow(
        10,
        Justify::Between,
        vec![
            dec,
            track,
            inc,
            bold(format!("{clamped}%"), TextSize::Sm, UiTone::Default),
        ],
    );
    let stops: Vec<SegItem> = PCT_STOPS
        .iter()
        .map(|s| {
            SegItem::ui(
                format!("compute-pct-{s}"),
                format!("{s}%"),
                clamped == *s,
                "set_budget_cap",
                json!({ "safety_margin_pct": s }),
            )
        })
        .collect();
    vcol(8, vec![bar, hrow(8, Justify::End, vec![segmented(stops)])])
}

fn overage_cap_controls(cents: u64, editing_custom: bool) -> UiNode {
    let is_preset = OVERAGE_PRESETS_CENTS.iter().any(|(c, _)| *c == cents);
    let mut items: Vec<SegItem> = OVERAGE_PRESETS_CENTS
        .iter()
        .map(|(preset, label)| {
            SegItem::ui(
                format!("compute-overage-{preset}"),
                *label,
                !editing_custom && cents == *preset,
                "set_overage_cap",
                json!({ "max_overage_cents": preset }),
            )
        })
        .collect();
    let custom_label = if !is_preset {
        format!("Custom (+{})", format_usd(cents))
    } else {
        "Custom".to_owned()
    };
    items.push(SegItem::ui(
        "compute-overage-custom",
        custom_label,
        editing_custom || !is_preset,
        "open_custom_overage_cap",
        json!({}),
    ));
    let row = hrow(
        12,
        Justify::Between,
        vec![
            text("Extra monthly budget", TextSize::Xs, UiTone::Muted),
            segmented(items),
        ],
    );
    if !editing_custom {
        return row;
    }
    let input = UiNode::TextInput {
        field_id: "compute-custom-overage".to_owned(),
        placeholder: "Extra USD/mo on top of included plan (e.g. 5)".to_owned(),
        value: format_usd_plain(cents),
        icon: Some("sliders-horizontal".to_owned()),
        shortcut_hint: None,
        masked: false,
        service: crate::manifest::UI_SERVICE.to_owned(),
        plugin_id: crate::manifest::ID.to_owned(),
        submit_action: Some("set_custom_overage_cap".to_owned()),
    };
    let save = Btn::ui("compute-custom-overage-save", "set_custom_overage_cap")
        .label("Save")
        .variant(ButtonVariant::Secondary)
        .fields(vec!["compute-custom-overage".to_owned()])
        .build();
    vcol(8, vec![row, input_with_action(input, save)])
}

fn format_usd(cents: u64) -> String {
    if cents.is_multiple_of(100) {
        format!("${}", cents / 100)
    } else {
        format!("${:.2}", cents as f64 / 100.0)
    }
}

fn format_usd_plain(cents: u64) -> String {
    if cents.is_multiple_of(100) {
        (cents / 100).to_string()
    } else {
        format!("{:.2}", cents as f64 / 100.0)
    }
}

fn uniform_u8(mut iter: impl Iterator<Item = u8>) -> Option<u8> {
    let first = iter.next()?;
    for v in iter {
        if v != first {
            return None;
        }
    }
    Some(first)
}

fn uniform_bool(mut iter: impl Iterator<Item = bool>) -> Option<bool> {
    let first = iter.next()?;
    for v in iter {
        if v != first {
            return None;
        }
    }
    Some(first)
}

fn uniform_opt_u64(mut iter: impl Iterator<Item = Option<u64>>) -> Option<Option<u64>> {
    let first = iter.next()?;
    for v in iter {
        if v != first {
            return None;
        }
    }
    Some(first)
}

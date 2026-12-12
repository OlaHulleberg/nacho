use nacho_contracts::ui::{
    Align, Axis, BorderSide, Justify, NodeColors, NodeStyle, SurfaceBg, TextSize, UiNode, UiTone,
};

use crate::math::{BreakdownRow, TimeBucket, UsageSummary, format_tokens, format_usd};
use crate::render::primitives::{badge, bold, boxed, card, hero_num, hrow, mono, text, vcol};

const COLOR_INPUT: &str = "#3B82F6";
const COLOR_CACHED: &str = "#10B981";
const COLOR_WRITE: &str = "#F59E0B";
const COLOR_OUTPUT: &str = "#8B5CF6";
const CHART_MAX_HEIGHT: u16 = 88;

pub(crate) fn render_metrics_tab(summary: &UsageSummary, show_cost: bool) -> UiNode {
    if summary.turn_count == 0 {
        return empty_metrics_state(show_cost);
    }
    let hero = render_hero_card(summary, show_cost);
    let mix = render_token_mix_card(summary);
    let chart = render_series_card(&summary.buckets, show_cost);
    let providers = render_breakdown_card("By Provider", &summary.by_provider, show_cost);
    let models = render_breakdown_card("By Model", &summary.by_model, show_cost);
    vcol(16, vec![hero, mix, chart, providers, models])
}

fn empty_metrics_state(show_cost: bool) -> UiNode {
    let title = if show_cost {
        "No recorded cost in this period"
    } else {
        "No recorded tokens in this period"
    };
    card(vec![
        bold(title, TextSize::Base, UiTone::Default),
        text(
            "Usage is recorded automatically whenever a local model step or ACP harness turn completes.",
            TextSize::Sm,
            UiTone::Muted,
        ),
    ])
}

fn render_hero_card(summary: &UsageSummary, show_cost: bool) -> UiNode {
    let primary = if show_cost {
        format_usd(summary.total_cost_usd)
    } else {
        format_tokens(summary.total_tokens)
    };
    let subtitle = if show_cost {
        format!(
            "{} total tokens across {} sessions ({} turns)",
            format_tokens(summary.total_tokens),
            summary.session_count,
            summary.turn_count
        )
    } else {
        format!(
            "{} estimated cost across {} sessions ({} turns)",
            format_usd(summary.total_cost_usd),
            summary.session_count,
            summary.turn_count
        )
    };
    let mut right = Vec::new();
    if summary.cache_savings_usd > 0.0001 {
        right.push(badge(
            format!("Saved {} via cache", format_usd(summary.cache_savings_usd)),
            UiTone::Success,
        ));
    }
    card(vec![
        hrow(
            12,
            Justify::Between,
            vec![
                vcol(
                    4,
                    vec![
                        text(
                            if show_cost { "Total cost" } else { "Total tokens" },
                            TextSize::Xs,
                            UiTone::Muted,
                        ),
                        hero_num(primary, 32),
                        text(subtitle, TextSize::Xs, UiTone::Muted),
                    ],
                ),
                hrow(8, Justify::End, right),
            ],
        ),
    ])
}

fn render_token_mix_card(summary: &UsageSummary) -> UiNode {
    let total = summary.total_tokens.max(1);
    let segments = [
        ("Input", summary.input_tokens, COLOR_INPUT),
        ("Cached", summary.cached_tokens, COLOR_CACHED),
        ("Cache write", summary.cache_write_tokens, COLOR_WRITE),
        (
            "Output",
            summary.output_tokens.saturating_add(summary.reasoning_tokens),
            COLOR_OUTPUT,
        ),
    ];
    let bar_children: Vec<UiNode> = segments
        .iter()
        .filter(|(_, count, _)| *count > 0)
        .map(|(_, count, color)| {
            let weight = ((*count * 100) / total).clamp(1, 100) as u8;
            boxed(
                NodeStyle {
                    axis: Axis::Horizontal,
                    flex_grow: Some(weight),
                    height: Some(8),
                    colors: Some(NodeColors {
                        bg: Some((*color).to_owned()),
                        ..NodeColors::default()
                    }),
                    ..NodeStyle::default()
                },
                Vec::new(),
            )
        })
        .collect();
    let bar = boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            gap: Some(2),
            height: Some(8),
            radius: Some(6),
            bg: Some(SurfaceBg::Panel),
            ..NodeStyle::default()
        },
        bar_children,
    );
    let legend: Vec<UiNode> = segments
        .iter()
        .map(|(label, count, color)| legend_item(label, *count, color))
        .collect();
    card(vec![
        bold("Token breakdown", TextSize::Sm, UiTone::Default),
        bar,
        hrow(16, Justify::Between, legend),
    ])
}

fn legend_item(label: &str, count: u64, color: &str) -> UiNode {
    let dot = boxed(
        NodeStyle {
            width: Some(8),
            height: Some(8),
            radius: Some(4),
            colors: Some(NodeColors {
                bg: Some(color.to_owned()),
                ..NodeColors::default()
            }),
            ..NodeStyle::default()
        },
        Vec::new(),
    );
    hrow(
        6,
        Justify::Start,
        vec![
            dot,
            text(label, TextSize::Xs, UiTone::Muted),
            mono(format_tokens(count), TextSize::Xs, UiTone::Default),
        ],
    )
}

fn render_series_card(buckets: &[TimeBucket], show_cost: bool) -> UiNode {
    let max_val = buckets
        .iter()
        .map(|b| if show_cost { b.cost_usd } else { b.tokens as f64 })
        .fold(0.0_f64, f64::max);
    let cols: Vec<UiNode> = buckets
        .iter()
        .map(|bucket| series_bar_col(bucket, max_val, show_cost))
        .collect();
    let first_label = buckets.first().map(|b| b.label.as_str()).unwrap_or("");
    let last_label = buckets.last().map(|b| b.label.as_str()).unwrap_or("");
    let peak_label = if show_cost {
        format!("Peak {}", format_usd(max_val))
    } else {
        format!("Peak {}", format_tokens(max_val.round() as u64))
    };
    card(vec![
        hrow(
            8,
            Justify::Between,
            vec![
                bold("Activity over time", TextSize::Sm, UiTone::Default),
                mono(peak_label, TextSize::Xs, UiTone::Muted),
            ],
        ),
        boxed(
            NodeStyle {
                axis: Axis::Horizontal,
                align: Some(Align::End),
                gap: Some(4),
                height: Some(CHART_MAX_HEIGHT),
                ..NodeStyle::default()
            },
            cols,
        ),
        hrow(
            8,
            Justify::Between,
            vec![
                mono(first_label, TextSize::Xs, UiTone::Muted),
                mono(last_label, TextSize::Xs, UiTone::Muted),
            ],
        ),
    ])
}

fn series_bar_col(bucket: &TimeBucket, max_val: f64, show_cost: bool) -> UiNode {
    let val = if show_cost {
        bucket.cost_usd
    } else {
        bucket.tokens as f64
    };
    let h = if max_val > 0.0 && val > 0.0 {
        ((val / max_val) * f64::from(CHART_MAX_HEIGHT))
            .round()
            .clamp(4.0, f64::from(CHART_MAX_HEIGHT)) as u16
    } else {
        2
    };
    boxed(
        NodeStyle {
            axis: Axis::Vertical,
            flex_grow: Some(1),
            height: Some(CHART_MAX_HEIGHT),
            justify: Some(Justify::End),
            ..NodeStyle::default()
        },
        vec![boxed(
            NodeStyle {
                axis: Axis::Vertical,
                height: Some(h),
                radius: Some(3),
                bg: Some(if val > 0.0 {
                    SurfaceBg::Accent
                } else {
                    SurfaceBg::Hover
                }),
                ..NodeStyle::default()
            },
            Vec::new(),
        )],
    )
}

fn render_breakdown_card(title: &str, rows: &[BreakdownRow], show_cost: bool) -> UiNode {
    let mut children = vec![bold(title, TextSize::Sm, UiTone::Default)];
    for row in rows.iter().take(12) {
        let primary = if show_cost {
            format_usd(row.cost_usd)
        } else {
            format_tokens(row.tokens)
        };
        let secondary = if show_cost {
            format_tokens(row.tokens)
        } else {
            format_usd(row.cost_usd)
        };
        let pct = row.share_pct.round().clamp(0.0, 100.0) as u32;
        children.push(boxed(
            NodeStyle {
                axis: Axis::Vertical,
                gap: Some(6),
                padding_y: Some(8),
                border: Some(BorderSide::Top),
                ..NodeStyle::default()
            },
            vec![
                hrow(
                    12,
                    Justify::Between,
                    vec![
                        hrow(
                            8,
                            Justify::Start,
                            vec![
                                text(&row.label, TextSize::Sm, UiTone::Default),
                                mono(format!("{} turns", row.turns), TextSize::Xs, UiTone::Muted),
                            ],
                        ),
                        hrow(
                            12,
                            Justify::End,
                            vec![
                                mono(secondary, TextSize::Xs, UiTone::Muted),
                                mono(format!("{pct}%"), TextSize::Xs, UiTone::Muted),
                                bold(primary, TextSize::Sm, UiTone::Default),
                            ],
                        ),
                    ],
                ),
                UiNode::Progress {
                    value: pct,
                    max: 100,
                    label: None,
                    tone: UiTone::Accent,
                    compact: true,
                    marker: None,
                    color: None,
                },
            ],
        ));
    }
    card(children)
}

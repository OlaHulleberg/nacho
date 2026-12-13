use nacho_contracts::ui::{Axis, Justify, NodeColors, NodeStyle, TextSize, UiNode, UiTone};

use super::metrics::dot;
use super::primitives::{badge, boxed, card, hrow, mono, text};
use crate::math::{UsageSummary, format_tokens, format_usd};

pub(super) fn render(summary: &UsageSummary) -> UiNode {
    let counts = [
        ("Input", summary.input_tokens, "#879FDC"),
        ("Cache read", summary.cached_tokens, "#57AE99"),
        ("Cache write", summary.cache_write_tokens, "#D7A254"),
        (
            "Output",
            summary
                .output_tokens
                .saturating_add(summary.reasoning_tokens),
            "#AF8AD1",
        ),
    ];
    let segments = counts
        .iter()
        .filter(|(_, count, _)| *count > 0)
        .map(|(_, count, color)| segment(*count, summary.total.tokens, color))
        .collect();
    let mut legend = Vec::new();
    for (name, count, color) in counts {
        if !legend.is_empty() {
            legend.push(UiNode::Spacer);
        }
        legend.push(boxed(
            NodeStyle {
                width: Some(106),
                gap: Some(4),
                ..NodeStyle::default()
            },
            vec![
                hrow(
                    6,
                    Justify::Start,
                    vec![dot(color), text(name, TextSize::Xs, UiTone::Muted)],
                ),
                mono(format_tokens(count), TextSize::Base, UiTone::Default),
            ],
        ));
    }
    let mut header = Vec::new();
    if summary.cache_savings_usd > 0.0001 {
        header.push(badge(
            format!("{} saved by caching", format_usd(summary.cache_savings_usd)),
            UiTone::Success,
        ));
    }
    let mut children = vec![
        UiNode::Row {
            gap: 8,
            children: legend,
        },
        hrow(2, Justify::Start, segments),
    ];
    children.extend(header);
    card(children)
}

fn segment(count: u64, total: u64, color: &str) -> UiNode {
    let weight = (count as f64 / total.max(1) as f64 * 255.)
        .round()
        .clamp(1., 255.);
    boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            flex_grow: Some(weight as u8),
            height: Some(8),
            radius: Some(2),
            colors: Some(NodeColors {
                bg: Some(color.to_owned()),
                ..NodeColors::default()
            }),
            ..NodeStyle::default()
        },
        Vec::new(),
    )
}

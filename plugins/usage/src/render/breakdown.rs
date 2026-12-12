use nacho_contracts::ui::{Align, Axis, BorderSide, Justify, NodeStyle, TextSize, UiNode, UiTone};
use serde_json::json;

use super::UsageRenderData;
use super::metrics::{Metric, source_icon};
use super::primitives::{SegItem, boxed, heading, hrow, mono, segmented, text, vcol};
use crate::math::{Amount, BreakdownRow, format_tokens, format_usd};
use crate::store::{Breakdown, UsagePeriod, UsageViewState};

pub(super) fn table(
    data: &UsageRenderData<'_>,
    providers: &[&BreakdownRow],
    metric: Metric,
) -> UiNode {
    let state = data.state;
    let title = hrow(
        8,
        Justify::Between,
        vec![heading("Breakdown", 24), selector(state)],
    );
    let mut rows = vec![
        title,
        columns(
            text(
                label(state.breakdown, state.period),
                TextSize::Xs,
                UiTone::Muted,
            ),
            match metric {
                Metric::Cost => ["Turns", "Tokens", "Share", "Cost"],
                Metric::Tokens => ["Turns", "Cost", "Share", "Tokens"],
            },
            UiTone::Muted,
        ),
    ];
    match state.breakdown {
        Breakdown::Time => {
            rows.extend(data.summary.buckets.iter().rev().map(|b| {
                entry(
                    data,
                    metric,
                    text(&b.label, TextSize::Sm, UiTone::Default),
                    &b.total,
                )
            }));
        }
        Breakdown::Provider | Breakdown::Model => {
            let models;
            let items = if state.breakdown == Breakdown::Model {
                models = metric.rank(&data.summary.by_model);
                &models
            } else {
                providers
            };
            rows.extend(items.iter().map(|row| {
                let mut label = Vec::new();
                label.extend(
                    row.provider_id
                        .as_deref()
                        .and_then(|id| source_icon(data, id)),
                );
                label.push(text(&row.label, TextSize::Sm, UiTone::Default));
                entry(data, metric, hrow(8, Justify::Start, label), &row.total)
            }));
        }
    }
    vcol(5, rows)
}

fn label(kind: Breakdown, period: UsagePeriod) -> &'static str {
    match kind {
        Breakdown::Model => "Model",
        Breakdown::Provider => "Provider",
        Breakdown::Time => match period {
            UsagePeriod::H24 => "Hour",
            UsagePeriod::D90 => "3 days",
            _ => "Day",
        },
    }
}

fn selector(state: &UsageViewState) -> UiNode {
    segmented(
        [Breakdown::Model, Breakdown::Provider, Breakdown::Time]
            .into_iter()
            .map(|kind| SegItem {
                id: format!("usage-breakdown-{kind:?}"),
                label: label(kind, state.period).to_owned(),
                active: state.breakdown == kind,
                action_id: "set_breakdown".to_owned(),
                payload: json!({ "breakdown": kind }),
            })
            .collect(),
    )
}

fn entry(data: &UsageRenderData<'_>, metric: Metric, name: UiNode, amount: &Amount) -> UiNode {
    let cost = format_usd(amount.cost_usd);
    let tokens = format_tokens(amount.tokens);
    let (primary, secondary) = match metric {
        Metric::Cost => (cost, tokens),
        Metric::Tokens => (tokens, cost),
    };
    columns(
        name,
        [
            &amount.turns.to_string(),
            &secondary,
            &metric.share(data.summary, amount),
            &primary,
        ],
        UiTone::Default,
    )
}

fn columns(name: UiNode, values: [&str; 4], tone: UiTone) -> UiNode {
    let mut line = vec![boxed(
        NodeStyle {
            axis: Axis::Vertical,
            flex_grow: Some(2),
            ..NodeStyle::default()
        },
        vec![name],
    )];
    for (index, value) in values.into_iter().enumerate() {
        let cell = if tone == UiTone::Muted {
            text(value, TextSize::Xs, tone)
        } else {
            let emphasis = if index == 3 {
                UiTone::Default
            } else {
                UiTone::Muted
            };
            mono(value, TextSize::Sm, emphasis)
        };
        line.push(boxed(
            NodeStyle {
                axis: Axis::Vertical,
                align: Some(Align::End),
                flex_grow: Some(1),
                max_width: Some(110),
                ..NodeStyle::default()
            },
            vec![cell],
        ));
    }
    boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            gap: Some(6),
            padding_y: Some(9),
            border: (tone == UiTone::Default).then_some(BorderSide::Top),
            ..NodeStyle::default()
        },
        line,
    )
}

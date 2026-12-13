use nacho_contracts::ui::{Align, BorderSide, Justify, NodeStyle, TextSize, UiNode, UiTone};
use serde_json::json;

use super::UsageRenderData;
use super::metrics::{Metric, source_icon};
use super::primitives::{
    SegItem, boxed, heading, hrow, mono, section_header, segmented, text, vcol,
};
use crate::math::{Amount, BreakdownRow, format_tokens};
use crate::store::{Breakdown, UsagePeriod, UsageViewState};

pub(super) fn table(
    data: &UsageRenderData<'_>,
    providers: &[&BreakdownRow],
    metric: Metric,
) -> UiNode {
    let state = data.state;
    let title = section_header(heading("Breakdown", 24), selector(state));
    let mut rows = vec![
        title,
        columns(
            text(
                label(state.breakdown, state.period),
                TextSize::Xs,
                UiTone::Muted,
            ),
            match metric {
                Metric::Cost => ["Calls", "Tokens", "Share", "Cost"],
                Metric::Tokens => ["Calls", "Cost", "Share", "Tokens"],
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
    let cost = amount.cost_label();
    let tokens = format_tokens(amount.tokens);
    let (primary, secondary) = match metric {
        Metric::Cost => (cost, tokens),
        Metric::Tokens => (tokens, cost),
    };
    columns(
        name,
        [
            &amount.calls.to_string(),
            &secondary,
            &metric.share(data.summary, amount),
            &primary,
        ],
        UiTone::Default,
    )
}

fn columns(name: UiNode, values: [&str; 4], tone: UiTone) -> UiNode {
    let mut numbers = Vec::new();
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
        numbers.push(boxed(
            NodeStyle {
                width: Some([44, 80, 60, 80][index]),
                align: Some(Align::End),
                ..NodeStyle::default()
            },
            vec![cell],
        ));
    }
    boxed(
        NodeStyle {
            padding_y: Some(8),
            border: (tone == UiTone::Default).then_some(BorderSide::Top),
            ..NodeStyle::default()
        },
        vec![section_header(
            boxed(
                NodeStyle {
                    width: Some(252),
                    ..NodeStyle::default()
                },
                vec![name],
            ),
            hrow(8, Justify::End, numbers),
        )],
    )
}

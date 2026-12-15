use nacho_contracts::ui::{Align, Justify, NodeColors, NodeStyle, TextSize, UiNode, UiTone};

use super::primitives::{
    boxed, card, heading, hero_num, hrow, icon, mono, section_header, text, vcol,
};
use super::{UsageRenderData, breakdown, chart, filters, mix, period_selector, provider_color};
use crate::math::{Amount, BreakdownRow, UsageSummary, format_tokens};

pub(super) const PROVIDER_LIMIT: usize = 4;

#[derive(Clone, Copy)]
pub(super) enum Metric {
    Cost,
    Tokens,
}

impl Metric {
    pub(super) fn value(self, amount: &Amount) -> f64 {
        match self {
            Self::Cost => amount.cost_usd,
            Self::Tokens => amount.tokens as f64,
        }
    }

    pub(super) fn display(self, amount: &Amount) -> String {
        match self {
            Self::Cost => amount.cost_label(),
            Self::Tokens => format_tokens(amount.tokens),
        }
    }

    pub(super) fn rank(self, rows: &[BreakdownRow]) -> Vec<&BreakdownRow> {
        let mut ranked: Vec<_> = rows.iter().collect();
        ranked.sort_by(|a, b| {
            self.value(&b.total)
                .total_cmp(&self.value(&a.total))
                .then_with(|| a.label.cmp(&b.label))
        });
        ranked
    }

    pub(super) fn share(self, summary: &UsageSummary, amount: &Amount) -> String {
        let total = self.value(&summary.total);
        if total <= 0.0 || matches!(self, Self::Cost) && amount.priced_calls == 0 {
            return "—".to_owned();
        }
        let pct = self.value(amount) * 100.0 / total;
        if pct > 0.0 && pct < 0.1 {
            "<0.1%".to_owned()
        } else {
            format!("{pct:.1}%")
        }
    }
}

pub(super) fn render_metrics_tab(data: &UsageRenderData<'_>, metric: Metric) -> UiNode {
    let summary = data.summary;
    let total = &summary.total;
    let partial = total.priced_calls > 0 && total.priced_calls < total.calls;
    let title = match metric {
        Metric::Cost if partial => "Known cost",
        Metric::Cost if total.priced_calls == 0 => "Cost",
        Metric::Cost => "Total cost",
        Metric::Tokens => "Total tokens",
    };
    let header = section_header(filters(data), period_selector(data.state.period));
    if total.calls == 0 {
        return vcol(
            22,
            vec![
                header,
                heading(title, 28),
                card(vec![
                    heading("No activity in this period", 22),
                    text(
                        "Try another period or filter. Model calls appear here as they finish.",
                        TextSize::Sm,
                        UiTone::Muted,
                    ),
                ]),
            ],
        );
    }
    let providers = metric.rank(&summary.by_provider);
    let mut left = vec![heading(title, 28), totals(summary, metric)];
    left.extend(
        providers
            .iter()
            .take(PROVIDER_LIMIT)
            .map(|row| provider(data, row, metric)),
    );
    if let Some(other) = other_provider_row(data, &providers, metric) {
        left.push(other);
    }
    let overview = UiNode::Grid {
        columns: 2,
        gap: 24,
        children: vec![vcol(12, left), chart::activity(data, &providers, metric)],
    };
    let mut sections = vec![vcol(12, vec![header, overview])];
    if partial {
        sections.push(text(
            format!(
                "* Cost and cost share include only {} of {} model calls with pricing.",
                total.priced_calls, total.calls
            ),
            TextSize::Sm,
            UiTone::Muted,
        ));
    }
    sections.push(mix::render(summary));
    sections.push(breakdown::table(data, &providers, metric));
    vcol(24, sections)
}

fn totals(summary: &UsageSummary, metric: Metric) -> UiNode {
    let total = &summary.total;
    let mut details = vec![match metric {
        Metric::Cost => format!("{} tokens", format_tokens(total.tokens)),
        Metric::Tokens if total.priced_calls == 0 => "Unpriced".to_owned(),
        Metric::Tokens => format!("{} cost", total.cost_label()),
    }];
    details.push(counted(total.calls, "model call"));
    if summary.session_count > 0 {
        details.push(counted(summary.session_count, "session"));
    }
    let value = metric.display(total);
    let size = match value.len() {
        0..=5 => 36,
        6..=7 => 28,
        _ => 24,
    };
    vcol(
        4,
        vec![
            hero_num(value, size),
            text(details.join("  ·  "), TextSize::Sm, UiTone::Muted),
        ],
    )
}

fn counted(count: usize, noun: &str) -> String {
    let plural = if count == 1 { "" } else { "s" };
    format!("{count} {noun}{plural}")
}

fn provider(data: &UsageRenderData<'_>, row: &BreakdownRow, metric: Metric) -> UiNode {
    let id = row.provider_id.as_deref().unwrap_or_default();
    let mut label = vec![dot(provider_color(data, id))];
    label.extend(source_icon(data, id));
    label.push(text(&row.label, TextSize::Base, UiTone::Default));
    let calls = counted(row.total.calls, "call");
    let value = metric.display(&row.total);
    let share = metric.share(data.summary, &row.total);
    let secondary = match metric {
        Metric::Cost => format!("{} tokens", format_tokens(row.total.tokens)),
        Metric::Tokens => row.total.cost_label(),
    };
    let detail = [share, secondary, calls]
        .into_iter()
        .filter(|v| v != "—")
        .collect::<Vec<_>>()
        .join("  ·  ");
    let title = section_header(
        hrow(8, Justify::Start, label),
        mono(value, TextSize::Base, UiTone::Default),
    );
    vcol(3, vec![title, text(detail, TextSize::Xs, UiTone::Muted)])
}

fn other_provider_row(
    data: &UsageRenderData<'_>,
    providers: &[&BreakdownRow],
    metric: Metric,
) -> Option<UiNode> {
    if providers.len() <= PROVIDER_LIMIT {
        return None;
    }
    let mut total = Amount::default();
    for row in providers.iter().skip(PROVIDER_LIMIT) {
        total.merge(&row.total);
    }
    let label = vec![
        dot(chart::OTHER_COLOR),
        text("Other", TextSize::Base, UiTone::Default),
    ];
    let calls = counted(total.calls, "call");
    let value = metric.display(&total);
    let share = metric.share(data.summary, &total);
    let secondary = match metric {
        Metric::Cost => format!("{} tokens", format_tokens(total.tokens)),
        Metric::Tokens => total.cost_label(),
    };
    let detail = [share, secondary, calls]
        .into_iter()
        .filter(|v| v != "—")
        .collect::<Vec<_>>()
        .join("  ·  ");
    let title = section_header(
        hrow(8, Justify::Start, label),
        mono(value, TextSize::Base, UiTone::Default),
    );
    Some(vcol(3, vec![title, text(detail, TextSize::Xs, UiTone::Muted)]))
}

pub(super) fn source_icon(data: &UsageRenderData<'_>, id: &str) -> Option<UiNode> {
    data.snapshots
        .iter()
        .find(|s| s.source_id == id)
        .and_then(|s| s.icon.as_deref())
        .filter(|s| !s.trim().is_empty())
        .map(|svg| icon(svg, 16, UiTone::Default))
}

pub(super) fn dot(color: &str) -> UiNode {
    boxed(
        NodeStyle {
            align: Some(Align::Center),
            height: Some(8),
            width: Some(8),
            radius: Some(4),
            colors: Some(NodeColors {
                bg: Some(color.to_owned()),
                ..NodeColors::default()
            }),
            ..NodeStyle::default()
        },
        Vec::new(),
    )
}

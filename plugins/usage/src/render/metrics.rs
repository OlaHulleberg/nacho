use nacho_contracts::ui::{Align, Justify, NodeColors, NodeStyle, TextSize, UiNode, UiTone};

use super::primitives::{boxed, card, heading, hero_num, hrow, icon, mono, text, vcol};
use super::{UsageRenderData, breakdown, chart, mix, period_selector, provider_color};
use crate::math::{Amount, BreakdownRow, UsageSummary, format_tokens, format_usd};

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

    pub(super) fn total(self, summary: &UsageSummary) -> f64 {
        match self {
            Self::Cost => summary.total_cost_usd,
            Self::Tokens => summary.total_tokens as f64,
        }
    }

    pub(super) fn format(self, value: f64) -> String {
        match self {
            Self::Cost => format_usd(value),
            Self::Tokens => format_tokens(value as u64),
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
        let total = self.total(summary);
        if total <= 0.0 {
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
    let title = match metric {
        Metric::Cost => "Total cost",
        Metric::Tokens => "Total tokens",
    };
    let header = hrow(
        8,
        Justify::Between,
        vec![heading(title, 32), period_selector(data.state.period)],
    );
    if summary.turn_count == 0 {
        return vcol(
            22,
            vec![
                header,
                card(vec![
                    heading("No activity in this period", 22),
                    text(
                        "Try a different period or filter. New turns appear here as they finish.",
                        TextSize::Sm,
                        UiTone::Muted,
                    ),
                ]),
            ],
        );
    }
    let providers = metric.rank(&summary.by_provider);
    let mut left = vec![totals(summary, metric)];
    left.extend(
        providers
            .iter()
            .take(PROVIDER_LIMIT)
            .map(|row| provider(data, row, metric)),
    );
    let overview = UiNode::Grid {
        columns: 2,
        gap: 36,
        children: vec![vcol(12, left), chart::activity(data, &providers, metric)],
    };
    vcol(
        24,
        vec![
            vcol(10, vec![header, overview]),
            mix::render(summary),
            breakdown::table(data, &providers, metric),
        ],
    )
}

fn totals(summary: &UsageSummary, metric: Metric) -> UiNode {
    let sessions = counted(summary.session_count, "session");
    let turns = counted(summary.turn_count, "turn");
    let secondary = match metric {
        Metric::Cost => format!("{} tokens", format_tokens(summary.total_tokens)),
        Metric::Tokens => format!("{} total cost", format_usd(summary.total_cost_usd)),
    };
    vcol(
        1,
        vec![
            hero_num(metric.format(metric.total(summary)), 38),
            text(
                format!("{secondary}  ·  {sessions}  ·  {turns}"),
                TextSize::Sm,
                UiTone::Muted,
            ),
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
    let turns = counted(row.total.turns, "turn");
    let value = metric.format(metric.value(&row.total));
    let share = metric.share(data.summary, &row.total);
    let detail = match metric {
        Metric::Cost => format!(
            "{share}  ·  {} tokens  ·  {turns}",
            format_tokens(row.total.tokens)
        ),
        Metric::Tokens => format!("{share}  ·  {}  ·  {turns}", format_usd(row.total.cost_usd)),
    };
    let title = hrow(
        8,
        Justify::Between,
        vec![
            hrow(8, Justify::Start, label),
            hrow(
                0,
                Justify::End,
                vec![mono(value, TextSize::Base, UiTone::Default)],
            ),
        ],
    );
    vcol(3, vec![title, text(detail, TextSize::Xs, UiTone::Muted)])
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

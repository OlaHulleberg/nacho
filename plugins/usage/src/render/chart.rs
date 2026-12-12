use base64::{Engine as _, engine::general_purpose::STANDARD};
use nacho_contracts::ui::{
    ImageFit, ImageSourceSpec, Justify, NodeStyle, TextSize, UiNode, UiTone,
};

use super::metrics::{Metric, PROVIDER_LIMIT};
use super::primitives::{bold, hrow, text, vcol};
use super::{UsageRenderData, provider_color};
use crate::math::BreakdownRow;
use crate::store::UsagePeriod;

const HEIGHT: u16 = 184;
const WIDTH: f64 = 400.0;

struct Series {
    color: &'static str,
    values: Vec<f64>,
}

pub(super) fn activity(
    data: &UsageRenderData<'_>,
    providers: &[&BreakdownRow],
    metric: Metric,
) -> UiNode {
    let series = provider_series(data, providers, metric);
    let peak = series
        .iter()
        .flat_map(|s| s.values.iter())
        .copied()
        .fold(0.0, f64::max);
    let scale = upper_bound(peak, metric);
    let period = data.state.period;
    let unit = match metric {
        Metric::Cost => "cost",
        Metric::Tokens => "tokens",
    };
    let title = match period {
        UsagePeriod::H24 => format!("Hourly {unit}"),
        UsagePeriod::D7 | UsagePeriod::D30 => format!("Daily {unit}"),
        UsagePeriod::D90 => format!("Three-day {unit}"),
    };
    let scope = if providers.len() > PROVIDER_LIMIT {
        format!("Top {PROVIDER_LIMIT} providers")
    } else {
        "By provider".to_owned()
    };
    let header = hrow(
        8,
        Justify::Between,
        vec![
            bold(&title, TextSize::Base, UiTone::Default),
            text(scope, TextSize::Xs, UiTone::Muted),
        ],
    );
    let alt = trend_summary(data, metric);
    let chart = plot(&series, scale, metric, alt);
    vcol(10, vec![header, chart, time_axis(period)])
}

fn trend_summary(data: &UsageRenderData<'_>, metric: Metric) -> String {
    let buckets = &data.summary.buckets;
    let peak = buckets
        .iter()
        .map(|b| metric.value(&b.total))
        .fold(0.0, f64::max);
    let trend: String = buckets
        .iter()
        .map(|b| {
            let relative = if peak > 0.0 {
                metric.value(&b.total) / peak
            } else {
                0.0
            };
            ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'][(relative * 7.).round() as usize]
        })
        .collect();
    format!("Combined {trend} · peak {}", metric.format(peak))
}

fn provider_series(
    data: &UsageRenderData<'_>,
    providers: &[&BreakdownRow],
    metric: Metric,
) -> Vec<Series> {
    providers
        .iter()
        .take(PROVIDER_LIMIT)
        .map(|row| {
            let id = row.provider_id.as_deref().unwrap_or_default();
            let values = data
                .summary
                .buckets
                .iter()
                .map(|b| {
                    b.providers
                        .get(id)
                        .map(|a| metric.value(a))
                        .unwrap_or_default()
                })
                .collect();
            Series {
                color: provider_color(data, id),
                values,
            }
        })
        .collect()
}

fn upper_bound(peak: f64, metric: Metric) -> f64 {
    let minimum: f64 = match metric {
        Metric::Cost => 0.0001,
        Metric::Tokens => 1.0,
    };
    let step = 10.0_f64.powf((peak / 4.0).log10().floor()) / 2.0;
    let interval = step.max(minimum);
    (peak / (4.0 * interval)).ceil().max(1.) * 4.0 * interval
}

fn time_axis(period: UsagePeriod) -> UiNode {
    let labels = match period {
        UsagePeriod::H24 => ["23h ago", "12h ago", "Now"],
        UsagePeriod::D7 => ["6d ago", "3d ago", "Now"],
        UsagePeriod::D30 => ["29d ago", "15d ago", "Now"],
        UsagePeriod::D90 => ["87d ago", "45d ago", "Now"],
    };
    let mut ticks = vec![UiNode::Box {
        style: NodeStyle {
            width: Some(34),
            ..NodeStyle::default()
        },
        children: Vec::new(),
    }];
    for (index, label) in labels.into_iter().enumerate() {
        if index > 0 {
            ticks.push(UiNode::Spacer);
        }
        ticks.push(text(label, TextSize::Xs, UiTone::Muted));
    }
    hrow(4, Justify::Start, ticks)
}

fn plot(series: &[Series], scale: f64, metric: Metric, description: String) -> UiNode {
    let mut svg = String::from(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="1368" height="600" viewBox="-56 -8 456 200" preserveAspectRatio="none">"#,
    );
    for i in 0..=4 {
        let y = i * HEIGHT / 4;
        let tick = metric
            .format(scale * f64::from(4 - i) / 4.)
            .replace(".0K", "K")
            .replace(".0M", "M")
            .replace(".0B", "B");
        svg.push_str(&format!(
            r##"<text x="-9" y="{}" fill="#898992" font-family="system-ui,sans-serif" font-size="12" text-anchor="end">{tick}</text><path d="M0 {y}H{WIDTH}" stroke="#888894" stroke-opacity=".23"/>"##, y + 4
        ));
    }
    for (index, line) in series.iter().enumerate().rev() {
        if line.values.iter().any(|v| *v > 0.0) {
            svg.push_str(&curve(line, scale, index));
        }
    }
    svg.push_str("</svg>");
    UiNode::Image {
        id: "usage-trend".to_owned(),
        source: ImageSourceSpec::Base64 {
            mime_type: "image/svg+xml".to_owned(),
            data_base64: STANDARD.encode(svg),
        },
        width: None,
        height: Some(HEIGHT + 16),
        radius: None,
        fit: ImageFit::Fill,
        alt: Some(description),
        lightbox: false,
    }
}

fn curve(series: &Series, scale: f64, index: usize) -> String {
    let color = series.color;
    let step = (WIDTH - 6.0) / series.values.len().saturating_sub(1).max(1) as f64;
    let mut path = String::new();
    let mut dots = String::new();
    let mut previous = 0.0;
    for (i, value) in series.values.iter().enumerate() {
        let x = 3.0 + i as f64 * step;
        let y = (1.0 - value / scale) * f64::from(HEIGHT);
        if i == 0 {
            path.push_str(&format!("M{x:.2} {y:.2}"));
        } else {
            let left = x - step * 0.63;
            let right = x - step * 0.37;
            path.push_str(&format!(
                "C{left:.2} {previous:.2} {right:.2} {y:.2} {x:.2} {y:.2}"
            ));
        }
        if series.values.len() == 7 && *value > 0.0 {
            dots.push_str(&format!(
                r#"<circle cx="{x:.2}" cy="{y:.2}" r="2.5" fill="{color}"/>"#
            ));
        }
        previous = y;
    }
    format!(
        r##"<defs><linearGradient id="s{index}" x2="0" y2="1"><stop stop-color="{color}" stop-opacity=".22"/><stop offset="1" stop-color="{color}" stop-opacity=".015"/></linearGradient></defs><path d="{path}V{HEIGHT}H3Z" fill="url(#s{index})"/><path d="{path}" fill="none" stroke="{color}" stroke-width="2" stroke-linecap="round"/>{dots}"##
    )
}

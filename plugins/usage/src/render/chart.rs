use std::fmt::Write as _;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use nacho_contracts::ui::{
    Align, Axis, ImageFit, ImageSourceSpec, Justify, NodeStyle, TextSize, UiNode, UiTone,
};

use super::metrics::{Metric, PROVIDER_LIMIT, dot};
use super::primitives::{bold, boxed, card, hrow, mono, section_header, text, vcol};
use super::{UsageRenderData, provider_color};
use crate::math::{Amount, BreakdownRow, TimeBucket};
use crate::store::UsagePeriod;

pub(super) const OTHER_COLOR: &str = "#80818B";
const PLOT_MIN_X: f64 = 1.0;
const PLOT_MAX_X: f64 = 599.0;
const PLOT_TOP_Y: f64 = 8.0;
const PLOT_BOTTOM_Y: f64 = 224.0;
const PLOT_HEIGHT: f64 = PLOT_BOTTOM_Y - PLOT_TOP_Y;
const CHART_HEIGHT_PX: u16 = 232;

struct Series {
    color: &'static str,
    values: Vec<Option<f64>>,
}

pub(super) fn activity(
    data: &UsageRenderData<'_>,
    providers: &[&BreakdownRow],
    metric: Metric,
) -> UiNode {
    let total = &data.summary.total;
    if matches!(metric, Metric::Cost) && total.priced_calls == 0 {
        return message(
            "Pricing unavailable",
            "These calls have no reported cost or model price. Token counts are still available.",
        );
    }
    if metric.value(total) == 0.0 {
        return match metric {
            Metric::Cost => message(
                "Zero cost reported",
                "The priced calls in this period total $0.00.",
            ),
            Metric::Tokens => message("No tokens reported", "These calls recorded zero tokens."),
        };
    }
    let period = data.state.period;
    let title = title(period, metric);
    let mut active = data
        .summary
        .buckets
        .iter()
        .filter(|b| metric.value(&b.total) > 0.0);
    let Some(peak) = active
        .clone()
        .max_by(|a, b| metric.value(&a.total).total_cmp(&metric.value(&b.total)))
    else {
        return message(&title, "No activity in this period.");
    };
    if active.nth(1).is_none() {
        return single_point(&title, peak, metric);
    }
    render_chart(data, providers, metric, &title)
}

fn render_chart(
    data: &UsageRenderData<'_>,
    providers: &[&BreakdownRow],
    metric: Metric,
    title: &str,
) -> UiNode {
    let series = build_series(data, providers, metric);
    let peak = series_peak(&series);
    if peak <= 0.0 {
        return message(title, "No activity in this period.");
    }
    let scale = nice_scale(peak, metric);
    let svg = plot_svg(&series, scale.maximum);
    let alt = description(title, &data.summary.buckets, providers, metric);
    let plot_col = boxed(
        NodeStyle {
            axis: Axis::Vertical,
            flex_grow: Some(1),
            gap: Some(6),
            ..NodeStyle::default()
        },
        vec![image(svg, alt), time_axis(data.state.period)],
    );
    let chart_row = boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            gap: Some(8),
            align: Some(Align::Start),
            ..NodeStyle::default()
        },
        vec![y_axis_labels(scale.step, metric), plot_col],
    );
    vcol(
        8,
        vec![bold(title, TextSize::Base, UiTone::Default), chart_row],
    )
}

fn title(period: UsagePeriod, metric: Metric) -> String {
    let unit = match metric {
        Metric::Cost => "cost",
        Metric::Tokens => "processed tokens",
    };
    match period {
        UsagePeriod::H24 => format!("Hourly {unit}"),
        UsagePeriod::D7 | UsagePeriod::D30 => format!("Daily {unit}"),
        UsagePeriod::D90 => format!("Three-day {unit}"),
    }
}

fn message(title: &str, detail: &str) -> UiNode {
    card(vec![
        bold(title, TextSize::Base, UiTone::Default),
        text(detail, TextSize::Sm, UiTone::Muted),
    ])
}

fn single_point(title: &str, bucket: &TimeBucket, metric: Metric) -> UiNode {
    let value = match metric {
        Metric::Tokens => format!("{} tokens", bucket.total.tokens),
        Metric::Cost => bucket.total.cost_label(),
    };
    card(vec![
        section_header(
            bold(title, TextSize::Base, UiTone::Default),
            text(&bucket.label, TextSize::Xs, UiTone::Muted),
        ),
        hrow(
            8,
            Justify::Start,
            vec![dot("#CD6A49"), mono(value, TextSize::Lg, UiTone::Default)],
        ),
        text(
            format!("Last call  ·  {}", utc_date(bucket.latest_ms)),
            TextSize::Sm,
            UiTone::Muted,
        ),
    ])
}

fn utc_date(timestamp_ms: u64) -> String {
    let days = timestamp_ms / 86_400_000 + 719_468;
    let era = days / 146_097;
    let day = days % 146_097;
    let year = (day - day / 1460 + day / 36524 - day / 146_096) / 365;
    let day_of_year = day - (365 * year + year / 4 - year / 100);
    let march_month = (5 * day_of_year + 2) / 153;
    let date = day_of_year - (153 * march_month + 2) / 5 + 1;
    let month = (march_month + 2) % 12 + 1;
    let year = year + era * 400 + u64::from(month <= 2);
    let minutes = timestamp_ms / 60_000;
    format!(
        "{year:04}-{month:02}-{date:02} {:02}:{:02} UTC",
        minutes / 60 % 24,
        minutes % 60
    )
}

fn description(
    title: &str,
    buckets: &[TimeBucket],
    providers: &[&BreakdownRow],
    metric: Metric,
) -> String {
    let mut description = format!("{title} by provider.");
    for bucket in buckets.iter().filter(|b| b.total.calls > 0) {
        let _ = write!(
            description,
            " {}: {}.",
            bucket.label,
            metric.display(&bucket.total)
        );
        for row in providers {
            let id = row.provider_id.as_deref().unwrap_or_default();
            if let Some(amount) = bucket.providers.get(id) {
                let _ = write!(description, " {} {}.", row.label, metric.display(amount));
            }
        }
    }
    description
}

fn time_axis(period: UsagePeriod) -> UiNode {
    let labels = match period {
        UsagePeriod::H24 => ["24h ago", "12h ago", "Now"],
        UsagePeriod::D7 => ["7d ago", "3.5d ago", "Now"],
        UsagePeriod::D30 => ["30d ago", "15d ago", "Now"],
        UsagePeriod::D90 => ["90d ago", "45d ago", "Now"],
    };
    hrow(
        4,
        Justify::Between,
        labels
            .into_iter()
            .map(|s| text(s, TextSize::Xs, UiTone::Muted))
            .collect(),
    )
}

fn build_series(
    data: &UsageRenderData<'_>,
    providers: &[&BreakdownRow],
    metric: Metric,
) -> Vec<Series> {
    let buckets = &data.summary.buckets;
    let top_ids: Vec<&str> = providers
        .iter()
        .take(PROVIDER_LIMIT)
        .map(|row| row.provider_id.as_deref().unwrap_or_default())
        .collect();
    let mut out: Vec<Series> = top_ids
        .iter()
        .map(|id| Series {
            color: provider_color(data, id),
            values: buckets
                .iter()
                .map(|bucket| provider_sample(bucket.providers.get(*id), metric))
                .collect(),
        })
        .collect();
    if providers.len() > PROVIDER_LIMIT {
        let other_ids: Vec<&str> = providers
            .iter()
            .skip(PROVIDER_LIMIT)
            .map(|row| row.provider_id.as_deref().unwrap_or_default())
            .collect();
        let values = buckets
            .iter()
            .map(|bucket| other_sample(bucket, &other_ids, metric))
            .collect();
        out.push(Series {
            color: OTHER_COLOR,
            values,
        });
    }
    out
}

fn provider_sample(amount: Option<&Amount>, metric: Metric) -> Option<f64> {
    let Some(amount) = amount else {
        return Some(0.0);
    };
    if matches!(metric, Metric::Cost) && amount.calls > 0 && amount.priced_calls == 0 {
        return None;
    }
    Some(metric.value(amount))
}

fn other_sample(bucket: &TimeBucket, ids: &[&str], metric: Metric) -> Option<f64> {
    let mut combined = Amount::default();
    for id in ids {
        if let Some(amount) = bucket.providers.get(*id) {
            combined.merge(amount);
        }
    }
    if combined.calls == 0 {
        return Some(0.0);
    }
    if matches!(metric, Metric::Cost) && combined.priced_calls == 0 {
        return None;
    }
    Some(metric.value(&combined))
}

fn series_peak(series: &[Series]) -> f64 {
    series
        .iter()
        .flat_map(|s| s.values.iter().copied().flatten())
        .fold(0.0_f64, f64::max)
}

#[derive(Clone, Copy)]
struct AxisScale {
    step: f64,
    maximum: f64,
}

fn nice_scale(peak: f64, metric: Metric) -> AxisScale {
    let raw_step = (peak / 3.0).max(1e-9);
    let magnitude = 10.0_f64.powf(raw_step.log10().floor());
    let mut step = [1.0, 2.0, 2.5, 5.0, 10.0]
        .into_iter()
        .map(|factor| factor * magnitude)
        .find(|candidate| *candidate >= raw_step)
        .unwrap_or(10.0 * magnitude);
    if matches!(metric, Metric::Tokens) {
        step = step.ceil().max(1.0);
    }
    AxisScale {
        step,
        maximum: step * 3.0,
    }
}

fn format_axis_label(value: f64, step: f64, metric: Metric) -> String {
    match metric {
        Metric::Tokens => format_token_tick(value),
        Metric::Cost => format_cost_tick(value, step),
    }
}

fn format_token_tick(value: f64) -> String {
    if value <= 0.0 {
        return "0".to_owned();
    }
    for (unit, suffix) in [(1e9, "B"), (1e6, "M"), (1e3, "K")] {
        if value >= unit {
            let scaled = value / unit;
            let rounded = (scaled * 10.0).round() / 10.0;
            if (rounded - rounded.round()).abs() < 1e-6 {
                return format!("{:.0}{suffix}", rounded.round());
            }
            return format!("{rounded:.1}{suffix}");
        }
    }
    format!("{:.0}", value.round())
}

fn format_cost_tick(value: f64, step: f64) -> String {
    if value <= 0.0 {
        return "$0".to_owned();
    }
    if step >= 1.0 && (value - value.round()).abs() < 1e-6 {
        return format!("${:.0}", value.round());
    }
    if step >= 0.01 {
        return format!("${value:.2}");
    }
    format!("${value:.4}")
}

fn y_axis_labels(step: f64, metric: Metric) -> UiNode {
    let ticks = [step * 3.0, step * 2.0, step, 0.0];
    let labels = ticks
        .into_iter()
        .map(|value| {
            boxed(
                NodeStyle {
                    axis: Axis::Horizontal,
                    height: Some(16),
                    justify: Some(Justify::End),
                    align: Some(Align::Center),
                    ..NodeStyle::default()
                },
                vec![text(
                    format_axis_label(value, step, metric),
                    TextSize::Xs,
                    UiTone::Muted,
                )],
            )
        })
        .collect();
    boxed(
        NodeStyle {
            axis: Axis::Vertical,
            width: Some(56),
            height: Some(CHART_HEIGHT_PX),
            justify: Some(Justify::Between),
            ..NodeStyle::default()
        },
        labels,
    )
}

fn plot_svg(series: &[Series], maximum: f64) -> String {
    let mut svg = String::from(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="1200" height="464" viewBox="0 0 600 232" preserveAspectRatio="none"><defs>"#,
    );
    for (idx, item) in series.iter().enumerate() {
        let _ = write!(
            svg,
            r#"<linearGradient id="s{idx}" gradientUnits="userSpaceOnUse" x1="0" y1="8" x2="0" y2="224"><stop offset="0" stop-color="{c}" stop-opacity=".20"/><stop offset=".65" stop-color="{c}" stop-opacity=".09"/><stop offset="1" stop-color="{c}" stop-opacity=".025"/></linearGradient>"#,
            c = item.color
        );
    }
    svg.push_str(
        r##"</defs><path d="M0 8H600 M0 80H600 M0 152H600" stroke="#87878F" stroke-opacity=".20" fill="none"/><path d="M0 224H600" stroke="#87878F" stroke-opacity=".32" fill="none"/>"##,
    );
    let mut areas = String::new();
    let mut strokes = String::new();
    for idx in (0..series.len()).rev() {
        append_series_paths(idx, &series[idx], maximum, &mut areas, &mut strokes);
    }
    svg.push_str(&areas);
    svg.push_str(&strokes);
    svg.push_str("</svg>");
    svg
}

fn append_series_paths(
    idx: usize,
    item: &Series,
    maximum: f64,
    areas: &mut String,
    strokes: &mut String,
) {
    let count = item.values.len();
    if count < 2 {
        return;
    }
    if item
        .values
        .iter()
        .copied()
        .flatten()
        .all(|value| value <= 0.0)
    {
        return;
    }
    let runs = contiguous_runs(&item.values, count, maximum);
    for points in runs {
        if points.len() < 2 {
            continue;
        }
        let line = smooth_bezier_path(&points);
        let first_x = points[0].0;
        let last_x = points[points.len() - 1].0;
        let _ = write!(
            areas,
            r#"<path d="{line} L{last_x:.2} {PLOT_BOTTOM_Y:.2} L{first_x:.2} {PLOT_BOTTOM_Y:.2} Z" fill="url(#s{idx})"/>"#
        );
        let _ = write!(
            strokes,
            r#"<path d="{line}" stroke="{}" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#,
            item.color
        );
    }
}

fn contiguous_runs(values: &[Option<f64>], count: usize, maximum: f64) -> Vec<Vec<(f64, f64)>> {
    let denom = (count.saturating_sub(1)).max(1) as f64;
    let mut runs = Vec::new();
    let mut current = Vec::new();
    for (idx, sample) in values.iter().enumerate() {
        let Some(value) = sample else {
            if !current.is_empty() {
                runs.push(std::mem::take(&mut current));
            }
            continue;
        };
        let x = PLOT_MIN_X + (PLOT_MAX_X - PLOT_MIN_X) * (idx as f64 / denom);
        let ratio = (value / maximum).clamp(0.0, 1.0);
        let y = PLOT_BOTTOM_Y - PLOT_HEIGHT * ratio;
        current.push((x, y));
    }
    if !current.is_empty() {
        runs.push(current);
    }
    runs
}

fn smooth_bezier_path(points: &[(f64, f64)]) -> String {
    let tangents = monotone_tangents(points);
    let mut path = format!("M{:.2} {:.2}", points[0].0, points[0].1);
    for i in 0..points.len() - 1 {
        let (x0, y0) = points[i];
        let (x1, y1) = points[i + 1];
        let dx = x1 - x0;
        let c1x = x0 + dx / 3.0;
        let c1y = (y0 + tangents[i] / 3.0).clamp(PLOT_TOP_Y, PLOT_BOTTOM_Y);
        let c2x = x1 - dx / 3.0;
        let c2y = (y1 - tangents[i + 1] / 3.0).clamp(PLOT_TOP_Y, PLOT_BOTTOM_Y);
        let _ = write!(
            path,
            " C{c1x:.2} {c1y:.2} {c2x:.2} {c2y:.2} {x1:.2} {y1:.2}"
        );
    }
    path
}

fn monotone_tangents(points: &[(f64, f64)]) -> Vec<f64> {
    let n = points.len();
    let mut tangents = vec![0.0; n];
    if n < 2 {
        return tangents;
    }
    tangents[0] = points[1].1 - points[0].1;
    tangents[n - 1] = points[n - 1].1 - points[n - 2].1;
    for i in 1..n - 1 {
        let a = points[i].1 - points[i - 1].1;
        let b = points[i + 1].1 - points[i].1;
        if a * b > 0.0 {
            let avg = (a + b).abs() * 0.5;
            let bound = avg.min(1.5 * a.abs()).min(1.5 * b.abs());
            tangents[i] = a.signum() * bound;
        }
    }
    tangents
}

fn image(svg: String, description: String) -> UiNode {
    UiNode::Image {
        id: "usage-trend".to_owned(),
        source: ImageSourceSpec::Base64 {
            mime_type: "image/svg+xml".to_owned(),
            data_base64: STANDARD.encode(svg),
        },
        width: None,
        height: Some(CHART_HEIGHT_PX),
        radius: None,
        fit: ImageFit::Fill,
        alt: Some(description),
        lightbox: false,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        OTHER_COLOR, PLOT_BOTTOM_Y, PLOT_TOP_Y, Series, format_axis_label, nice_scale, plot_svg,
        smooth_bezier_path, utc_date,
    };
    use crate::render::metrics::Metric;

    #[test]
    fn point_dates_use_utc_and_include_leap_days() {
        assert_eq!(utc_date(0), "1970-01-01 00:00 UTC");
        assert_eq!(utc_date(1_709_251_199_999), "2024-02-29 23:59 UTC");
        assert_eq!(utc_date(1_709_251_200_000), "2024-03-01 00:00 UTC");
    }

    #[test]
    fn nice_scale_matches_reference_ticks() {
        let cost = nice_scale(51.0, Metric::Cost);
        assert_eq!(cost.step, 20.0);
        assert_eq!(cost.maximum, 60.0);
        assert_eq!(format_axis_label(cost.maximum, cost.step, Metric::Cost), "$60");
        assert_eq!(format_axis_label(0.0, cost.step, Metric::Cost), "$0");

        let tokens = nice_scale(120_000_000.0, Metric::Tokens);
        assert_eq!(tokens.step, 50_000_000.0);
        assert_eq!(tokens.maximum, 150_000_000.0);
        assert_eq!(
            format_axis_label(tokens.maximum, tokens.step, Metric::Tokens),
            "150M"
        );
    }

    #[test]
    fn bezier_svg_renders_gradients_smooth_curves_and_gaps() {
        let svg = plot_svg(
            &[
                Series {
                    color: "#CD6A49",
                    values: vec![Some(0.0), Some(40.0), None, Some(20.0), Some(50.0)],
                },
                Series {
                    color: OTHER_COLOR,
                    values: vec![Some(10.0), Some(10.0), Some(0.0), Some(0.0), Some(15.0)],
                },
            ],
            60.0,
        );
        assert!(svg.contains(r#"width="1200" height="464" viewBox="0 0 600 232""#));
        assert!(svg.contains(r#"<linearGradient id="s0""#));
        assert!(svg.contains(r##"stroke="#CD6A49" stroke-width="1.8""##));
        assert!(svg.contains(r#"fill="url(#s0)""#));
        assert!(svg.contains(" C"));
        assert!(!svg.contains("<rect"));
    }

    #[test]
    fn monotone_curve_stays_within_plot_bounds() {
        let points = [
            (1.0, PLOT_BOTTOM_Y),
            (150.0, PLOT_BOTTOM_Y),
            (300.0, PLOT_TOP_Y),
            (450.0, PLOT_BOTTOM_Y),
            (599.0, PLOT_BOTTOM_Y),
        ];
        let path = smooth_bezier_path(&points);
        for token in path.split_whitespace() {
            let trimmed = token.trim_start_matches(['M', 'C']);
            if let Ok(val) = trimmed.parse::<f64>() {
                assert!(val >= 0.0);
                assert!(val <= 600.0);
            }
        }
    }
}

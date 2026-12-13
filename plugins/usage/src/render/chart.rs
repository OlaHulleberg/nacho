use base64::{Engine as _, engine::general_purpose::STANDARD};
use nacho_contracts::ui::{ImageFit, ImageSourceSpec, Justify, TextSize, UiNode, UiTone};

use super::metrics::{Metric, PROVIDER_LIMIT, dot};
use super::primitives::{bold, card, hrow, mono, section_header, text, vcol};
use super::{UsageRenderData, provider_color};
use crate::math::{BreakdownRow, TimeBucket};
use crate::store::UsagePeriod;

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
    let scope = if providers.len() > PROVIDER_LIMIT {
        "Gray includes other providers"
    } else {
        "By provider"
    };
    let header = section_header(
        bold(&title, TextSize::Base, UiTone::Default),
        text(scope, TextSize::Xs, UiTone::Muted),
    );
    let alt = description(&title, &data.summary.buckets, providers, metric);
    let svg = plot(data, providers, metric, metric.value(&peak.total));
    let top = metric.display(&peak.total);
    vcol(
        8,
        vec![
            header,
            mono(
                format!("Peak {top} · {}", peak.label),
                TextSize::Xs,
                UiTone::Muted,
            ),
            image(svg, alt),
            time_axis(period),
        ],
    )
}

fn title(period: UsagePeriod, metric: Metric) -> String {
    let unit = match metric {
        Metric::Cost => "cost",
        Metric::Tokens => "tokens",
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
            vec![dot("#D78964"), mono(value, TextSize::Lg, UiTone::Default)],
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
        description.push_str(&format!(
            " {}: {}.",
            bucket.label,
            metric.display(&bucket.total)
        ));
        for row in providers {
            let id = row.provider_id.as_deref().unwrap_or_default();
            if let Some(amount) = bucket.providers.get(id) {
                description.push_str(&format!(" {} {}.", row.label, metric.display(amount)));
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

fn plot(
    data: &UsageRenderData<'_>,
    providers: &[&BreakdownRow],
    metric: Metric,
    peak: f64,
) -> String {
    let buckets = &data.summary.buckets;
    let step = 400.0 / buckets.len() as f64;
    let width = (step * 0.7).min(28.0);
    let mut svg = String::from(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="1200" height="360" viewBox="0 0 400 120" preserveAspectRatio="none">"#,
    );
    svg.push_str(
        r##"<path d="M0 0H400M0 60H400M0 120H400" stroke="#888894" stroke-opacity=".4"/>"##,
    );
    for (index, bucket) in buckets.iter().enumerate() {
        let x = step * (index as f64 + 0.5) - width / 2.0;
        let mut sum = 0.0;
        for row in providers.iter().take(PROVIDER_LIMIT) {
            let id = row.provider_id.as_deref().unwrap_or_default();
            if let Some(amount) = bucket.providers.get(id) {
                let height = metric.value(amount) / peak * 120.0;
                sum += height;
                svg.push_str(&bar(x, width, sum, height, provider_color(data, id)));
            }
        }
        if providers.len() > PROVIDER_LIMIT {
            let total = metric.value(&bucket.total) / peak * 120.0;
            svg.push_str(&bar(x, width, total, total - sum, "#898992"));
        }
    }
    svg.push_str("</svg>");
    svg
}

fn bar(x: f64, width: f64, top: f64, height: f64, color: &str) -> String {
    if height <= 0.0 {
        return String::new();
    }
    let y = 120.0 - top;
    format!(
        r#"<rect x="{x:.2}" y="{y:.2}" width="{width:.2}" height="{height:.2}" fill="{color}"/>"#
    )
}

fn image(svg: String, description: String) -> UiNode {
    UiNode::Image {
        id: "usage-trend".to_owned(),
        source: ImageSourceSpec::Base64 {
            mime_type: "image/svg+xml".to_owned(),
            data_base64: STANDARD.encode(svg),
        },
        width: None,
        height: Some(120),
        radius: None,
        fit: ImageFit::Fill,
        alt: Some(description),
        lightbox: false,
    }
}

#[cfg(test)]
mod tests {
    use super::utc_date;

    #[test]
    fn point_dates_use_utc_and_include_leap_days() {
        assert_eq!(utc_date(0), "1970-01-01 00:00 UTC");
        assert_eq!(utc_date(1_709_251_199_999), "2024-02-29 23:59 UTC");
        assert_eq!(utc_date(1_709_251_200_000), "2024-03-01 00:00 UTC");
    }
}

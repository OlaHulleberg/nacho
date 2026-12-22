use chrono::{DateTime, Local, Utc};
use gpui::{Div, Hsla, Stateful, StatefulInteractiveElement as _, Styled as _};
use gpui_component::tooltip::Tooltip;

pub(crate) fn with_tooltip(
    el: Stateful<Div>,
    timestamp_ms: Option<u64>,
    label: Option<String>,
    muted: Hsla,
) -> Stateful<Div> {
    let Some(time) = timestamp_ms.and_then(utc_time) else {
        return match label {
            Some(label) => {
                el.tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx))
            }
            None => el,
        };
    };
    el.tooltip(move |window, cx| {
        let text = tooltip_text(label.as_deref(), time.with_timezone(&Local).naive_local());
        Tooltip::new(text)
            .text_xs()
            .text_color(muted)
            .build(window, cx)
    })
}

fn utc_time(ms: u64) -> Option<DateTime<Utc>> {
    if !(1..=253_402_300_799_999).contains(&ms) {
        return None;
    }
    DateTime::from_timestamp_millis(i64::try_from(ms).ok()?)
}

fn tooltip_text(label: Option<&str>, time: chrono::NaiveDateTime) -> String {
    let stamp = time.format("%b %-d, %Y · %H:%M:%S");
    match label {
        Some(label) => format!("{label} · {stamp}"),
        None => stamp.to_string(),
    }
}

#[test]
fn formats_in_the_viewers_zone_and_keeps_disclosure_labels() {
    let offset = chrono::FixedOffset::west_opt(7 * 3600).unwrap();
    let time = utc_time(1_709_251_200_000)
        .unwrap()
        .with_timezone(&offset)
        .naive_local();
    assert_eq!(tooltip_text(None, time), "Feb 29, 2024 · 17:00:00");
    assert_eq!(
        tooltip_text(Some("Read file"), time),
        "Read file · Feb 29, 2024 · 17:00:00"
    );
    assert!(utc_time(0).is_none());
    assert!(utc_time(u64::MAX).is_none());
}

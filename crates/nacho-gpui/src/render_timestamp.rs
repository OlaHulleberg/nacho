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

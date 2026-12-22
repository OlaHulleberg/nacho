use chrono::{DateTime, Local, Utc};
use gpui::{
    AnyElement, Div, Hsla, IntoElement as _, ParentElement as _, Stateful,
    StatefulInteractiveElement as _, Styled as _, div, px,
};
use gpui_component::tooltip::Tooltip;
use nacho_contracts::ui::{Axis, Justify, NodeStyle, UiNode};

use crate::ui_renderer::RenderCtx;

pub(crate) struct InlineTimestamp {
    group: String,
    time: DateTime<Utc>,
}

fn matches_row(style: &NodeStyle, group: &str) -> bool {
    style.axis == Axis::Horizontal
        && style.reveal_on_hover_group.as_deref() == Some(group)
        && style.hover_timestamp_ms.is_none()
}

fn inline_timestamp(style: &NodeStyle, children: &[UiNode]) -> Option<InlineTimestamp> {
    let time = utc_time(style.hover_timestamp_ms?)?;
    let group = style.hover_group.as_ref()?;
    children
        .iter()
        .any(|child| matches!(child, UiNode::Box { style, .. } if matches_row(style, group)))
        .then(|| InlineTimestamp {
            group: group.clone(),
            time,
        })
}

pub(crate) fn box_content(
    rctx: &mut RenderCtx<'_, '_>,
    style: &NodeStyle,
    children: &[UiNode],
    render: impl FnOnce(&mut RenderCtx<'_, '_>) -> Vec<AnyElement>,
) -> (Vec<AnyElement>, Option<u64>) {
    let inline = inline_timestamp(style, children);
    let tooltip_ms = style.hover_timestamp_ms.filter(|_| inline.is_none());
    let parent = std::mem::replace(&mut rctx.inline_timestamp, inline);
    let mut rendered = render(rctx);
    rctx.inline_timestamp = parent;
    if let Some(stamp) = rctx
        .inline_timestamp
        .take_if(|stamp| matches_row(style, &stamp.group))
    {
        let text = tooltip_text(None, stamp.time.with_timezone(&Local).naive_local());
        let label = div()
            .min_w_0()
            .truncate()
            .text_xs()
            .line_height(px(16.))
            .text_color(rctx.palette.muted)
            .child(text)
            .into_any_element();
        let index = if style.justify == Some(Justify::End) {
            0
        } else {
            rendered.len()
        };
        rendered.insert(index, label);
    }
    (rendered, tooltip_ms)
}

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
fn inline_time_requires_a_matching_horizontal_reveal_row() {
    let mut owner = NodeStyle {
        hover_group: Some("entry".into()),
        hover_timestamp_ms: Some(1709251200000),
        ..Default::default()
    };
    let row = |group: &str, axis, ms| UiNode::Box {
        style: NodeStyle {
            axis,
            reveal_on_hover_group: Some(group.into()),
            hover_timestamp_ms: ms,
            ..Default::default()
        },
        children: Vec::new(),
    };
    let actions = [row("entry", Axis::Horizontal, None)];
    assert!(inline_timestamp(&owner, &actions).is_some());
    for child in [
        row("other", Axis::Horizontal, None),
        row("entry", Axis::Vertical, None),
        row("entry", Axis::Horizontal, Some(1000)),
    ] {
        assert!(inline_timestamp(&owner, &[child]).is_none());
    }
    for ms in [None, Some(0), Some(u64::MAX)] {
        owner.hover_timestamp_ms = ms;
        assert!(inline_timestamp(&owner, &actions).is_none());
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

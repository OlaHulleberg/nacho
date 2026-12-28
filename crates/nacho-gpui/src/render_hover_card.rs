use std::rc::Rc;

use gpui::{
    Div, FontWeight, InteractiveElement as _, ParentElement as _, Stateful,
    StatefulInteractiveElement as _, Styled as _, Window, div, px,
};
use gpui_component::tooltip::Tooltip;
use gpui_component::{h_flex, v_flex};
use nacho_contracts::ui::{
    HoverCard, HoverCardRow, HoverCardSection, HoverCardStatus, NodeStyle,
};

use crate::theme::{NachoPalette, ui_mono};
use crate::ui_renderer::{tone_dot_color, tone_fg};

const CARD_WIDTH: f32 = 320.;
const WINDOW_MARGIN: f32 = 52.;
const LABEL_WIDTH: f32 = 76.;
const SECTION_LINES: usize = 8;

pub(crate) fn with_hover(
    el: Stateful<Div>,
    style: &NodeStyle,
    timestamp_ms: Option<u64>,
    palette: NachoPalette,
) -> Stateful<Div> {
    let Some(card) = style.hover_card.as_deref() else {
        return crate::render_timestamp::with_tooltip(el, timestamp_ms, None, palette.muted);
    };
    let card = Rc::new(card.clone());
    el.tooltip(move |window, cx| {
        let card = card.clone();
        Tooltip::element(move |window, _| render_card(&card, palette, window))
            .p_3()
            .rounded(px(10.))
            .shadow_lg()
            .build(window, cx)
    })
}

fn render_card(card: &HoverCard, palette: NachoPalette, window: &Window) -> Div {
    let width = (window.viewport_size().width.as_f32() - WINDOW_MARGIN).clamp(1., CARD_WIDTH);
    v_flex()
        .debug_selector(|| "hover-card".to_owned())
        .w(px(width))
        .gap_2()
        .text_size(px(12.))
        .line_height(px(17.))
        .child(
            div()
                .w_full()
                .text_size(px(13.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(card.title.clone()),
        )
        .children(card.status.as_ref().map(|status| render_status(status, palette)))
        .children(render_rows(&card.rows, palette))
        .children(card.sections.iter().map(|section| render_section(section, palette)))
        .children(card.footer.as_ref().map(|footer| {
            div()
                .w_full()
                .truncate()
                .font_family(ui_mono())
                .text_size(px(10.))
                .text_color(palette.muted)
                .child(footer.clone())
        }))
}

fn render_status(status: &HoverCardStatus, palette: NachoPalette) -> Div {
    h_flex()
        .gap(px(6.))
        .text_color(palette.muted)
        .child(
            div()
                .size(px(7.))
                .flex_shrink_0()
                .rounded_full()
                .bg(tone_dot_color(status.tone, palette)),
        )
        .child(status.label.clone())
}

fn render_rows(rows: &[HoverCardRow], palette: NachoPalette) -> Option<Div> {
    let rows = rows.iter().map(|row| {
        let value = div().flex_1().min_w_0().child(row.value.clone());
        h_flex()
            .w_full()
            .items_start()
            .gap_2()
            .child(
                div()
                    .w(px(LABEL_WIDTH))
                    .flex_shrink_0()
                    .text_color(palette.muted)
                    .child(row.label.clone()),
            )
            .child(if row.mono {
                value.font_family(ui_mono()).text_size(px(11.))
            } else {
                value
            })
    });
    (rows.len() > 0).then(|| v_flex().w_full().gap(px(3.)).children(rows))
}

fn render_section(section: &HoverCardSection, palette: NachoPalette) -> Div {
    v_flex()
        .w_full()
        .pt_2()
        .gap(px(2.))
        .border_t_1()
        .border_color(palette.hairline_soft)
        .child(
            div()
                .text_size(px(11.))
                .text_color(palette.muted)
                .child(section.label.clone()),
        )
        .child(
            div()
                .w_full()
                .line_clamp(SECTION_LINES)
                .text_ellipsis()
                .text_color(tone_fg(section.tone, palette))
                .child(section.text.clone()),
        )
}

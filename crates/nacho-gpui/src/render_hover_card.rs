use std::rc::Rc;
use std::time::Duration;

use gpui::{
    AppContext as _, Context, Div, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Stateful, StatefulInteractiveElement as _, Styled as _, Task,
    Window, div, px,
};
use gpui_component::tooltip::Tooltip;
use gpui_component::{h_flex, v_flex};
use nacho_contracts::ui::{
    HoverCard, HoverCardRow, HoverCardSection, HoverCardStatus, NodeStyle,
};

use crate::theme::{NachoPalette, ui_mono};
use crate::ui_renderer::{tone_dot_color, tone_fg};

const OUTER_WIDTH: f32 = 320.;
const PADDING: f32 = 12.;
const CHROME: f32 = 2. * (PADDING + 1.);
const WINDOW_MARGIN: f32 = 24.;
const LABEL_WIDTH: f32 = 76.;
const VALUE_LINES: usize = 3;
const SECTION_LINES: usize = 8;

pub(crate) struct HoverCardView {
    card: Rc<HoverCard>,
    palette: NachoPalette,
    _tick: Option<Task<()>>,
}

impl HoverCardView {
    pub(crate) fn new(card: Rc<HoverCard>, palette: NachoPalette, cx: &mut Context<Self>) -> Self {
        let live = card
            .status
            .as_ref()
            .is_some_and(|status| status.started_at_ms.is_some());
        let tick = live.then(|| {
            cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_secs(1)).await;
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        return;
                    }
                }
            })
        });
        Self {
            card,
            palette,
            _tick: tick,
        }
    }
}

impl Render for HoverCardView {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        render_card(&self.card, self.palette, window)
    }
}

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
        let view = cx.new(|cx| HoverCardView::new(card.clone(), palette, cx));
        Tooltip::element(move |_, _| view.clone())
            .p(px(PADDING))
            .rounded(px(10.))
            .shadow_lg()
            .build(window, cx)
    })
}

fn render_card(card: &HoverCard, palette: NachoPalette, window: &Window) -> Div {
    let viewport = window.viewport_size();
    let width = (viewport.width.as_f32() - WINDOW_MARGIN).min(OUTER_WIDTH) - CHROME;
    let height = viewport.height.as_f32() - WINDOW_MARGIN - CHROME;
    let content = v_flex()
        .w_full()
        .flex_shrink_0()
        .gap_2()
        .child(
            div()
                .w_full()
                .overflow_hidden()
                .text_size(px(13.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(card.title.clone()),
        )
        .children(card.status.as_ref().map(|status| render_status(status, palette)))
        .children(render_rows(&card.rows, palette))
        .children(card.sections.iter().map(|section| render_section(section, palette)))
        .children(card.footer.as_deref().map(|footer| render_footer(footer, palette)));
    v_flex()
        .debug_selector(|| "hover-card".to_owned())
        .w(px(width.max(1.)))
        .max_h(px(height.max(1.)))
        .overflow_hidden()
        .text_size(px(12.))
        .line_height(px(17.))
        .child(content)
}

fn render_footer(footer: &str, palette: NachoPalette) -> Div {
    div()
        .w_full()
        .truncate()
        .font_family(ui_mono())
        .text_size(px(10.))
        .text_color(palette.muted)
        .child(footer.to_owned())
}

pub(crate) fn status_label(status: &HoverCardStatus, now_ms: u64) -> String {
    let elapsed = status
        .started_at_ms
        .and_then(|started| now_ms.checked_sub(started));
    let Some(ms) = elapsed else {
        return status.label.clone();
    };
    let seconds = ms / 1000;
    let elapsed = match (seconds / 3600, seconds / 60 % 60, seconds % 60) {
        (0, 0, seconds) => format!("{seconds}s"),
        (0, minutes, seconds) => format!("{minutes}m {seconds}s"),
        (hours, minutes, _) => format!("{hours}h {minutes}m"),
    };
    format!("{} · {elapsed}", status.label)
}

fn render_status(status: &HoverCardStatus, palette: NachoPalette) -> Div {
    let now_ms = u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or_default();
    h_flex()
        .w_full()
        .gap(px(6.))
        .text_color(palette.muted)
        .child(
            div()
                .size(px(7.))
                .flex_shrink_0()
                .rounded_full()
                .bg(tone_dot_color(status.tone, palette)),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .child(status_label(status, now_ms)),
        )
}

fn render_rows(rows: &[HoverCardRow], palette: NachoPalette) -> Option<Div> {
    let rows = rows.iter().map(|row| {
        let value = div()
            .flex_1()
            .min_w_0()
            .line_clamp(VALUE_LINES)
            .text_ellipsis()
            .child(row.value.clone());
        h_flex()
            .w_full()
            .items_start()
            .gap_2()
            .child(
                div()
                    .w(px(LABEL_WIDTH))
                    .flex_shrink_0()
                    .truncate()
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

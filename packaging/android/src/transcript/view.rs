use super::{Block, Kind, Row, SessionEvent, project};
use gpui::{App, Div, FontWeight, HighlightStyle, StyledText, Window, div, prelude::*, px, rgb};

const BG: u32 = 0x111419;
const CARD: u32 = 0x1c2129;
const PRIMARY: u32 = 0xf6f7f9;
const MUTED: u32 = 0xa7b0bf;
const ACCENT: u32 = 0xffbb63;
const RED: u32 = 0xffab9f;
const GREEN: u32 = 0x8edcb0;
const PAGE: usize = 40;

pub fn render(events: &[SessionEvent], draft: &str) -> impl IntoElement + use<> {
    Transcript {
        key: format!("history-{}", events.first().map_or("", |e| &e.session_id)),
        rows: project(events, draft),
    }
}

#[derive(IntoElement)]
struct Transcript {
    key: String,
    rows: Vec<Row>,
}

impl RenderOnce for Transcript {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let visible = window.use_keyed_state(self.key, cx, |_, _| PAGE);
        let skip = self.rows.len().saturating_sub(*visible.read(cx));
        let mut stack = column().gap(px(14.));
        if skip > 0 {
            let earlier = small()
                .id("earlier-messages")
                .py(px(12.))
                .text_center()
                .text_color(rgb(ACCENT))
                .child("Show earlier messages")
                .on_click(move |_, _, cx| {
                    visible.update(cx, |count, cx| {
                        *count += PAGE;
                        cx.notify();
                    });
                });
            stack = stack.child(earlier);
        }
        stack.children(self.rows.into_iter().skip(skip).map(card))
    }
}

fn column() -> Div {
    div()
        .flex()
        .flex_col()
        .flex_none()
        .w_full()
        .min_w_0()
        .whitespace_normal()
}

fn small() -> Div {
    div()
        .w_full()
        .min_w_0()
        .text_size(px(14.))
        .line_height(px(20.))
}

fn card(row: Row) -> Div {
    let title_color = match row.kind {
        Kind::Pending | Kind::Assistant => ACCENT,
        Kind::Failure => RED,
        Kind::Tool => PRIMARY,
        Kind::User | Kind::Note => MUTED,
    };
    let title = small()
        .text_color(rgb(title_color))
        .font_weight(FontWeight::SEMIBOLD)
        .child(row.title);
    let body = column()
        .gap(px(6.))
        .text_color(rgb(PRIMARY))
        .text_size(px(16.))
        .line_height(px(24.))
        .child(title)
        .children(row.blocks.into_iter().map(block));
    match row.kind {
        Kind::User => column()
            .pl(px(24.))
            .child(body.p(px(12.)).bg(rgb(CARD)).rounded(px(14.))),
        Kind::Assistant => body,
        Kind::Note => body.text_color(rgb(MUTED)),
        _ => body.bg(rgb(CARD)).rounded(px(10.)).p(px(10.)),
    }
}

fn block(block: Block) -> Div {
    match block {
        Block::Text(text) => div().w_full().min_w_0().child(text),
        Block::Note(text) => small().text_color(rgb(MUTED)).child(text),
        Block::Code { language, text } => {
            let mut panel = column()
                .gap(px(4.))
                .p(px(9.))
                .bg(rgb(BG))
                .border_1()
                .border_color(rgb(0x303743))
                .rounded(px(8.));
            if !language.is_empty() {
                panel = panel.child(small().text_color(rgb(MUTED)).child(language.clone()));
            }
            let code = if matches!(language.as_str(), "diff" | "patch") {
                diff(text)
            } else {
                StyledText::new(text)
            };
            panel.child(small().font_family("Droid Sans Mono").child(code))
        }
    }
}

fn diff(text: String) -> StyledText {
    let mut offset = 0;
    let mut highlights = Vec::new();
    for line in text.split_inclusive('\n') {
        let start = offset;
        offset += line.len();
        let color = match line.as_bytes().first() {
            Some(b'+') => GREEN,
            Some(b'-') => RED,
            Some(b'@') => ACCENT,
            _ => continue,
        };
        let style = HighlightStyle {
            color: Some(rgb(color).into()),
            ..Default::default()
        };
        highlights.push((start..offset, style));
    }
    StyledText::new(text).with_highlights(highlights)
}

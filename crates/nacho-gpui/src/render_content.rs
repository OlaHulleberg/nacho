use gpui::{
    AnyElement, FontWeight, Hsla, IntoElement, ParentElement as _, SharedString, Styled as _, div,
    img, px, relative, rgba,
};
use gpui_component::spinner::Spinner;
use gpui_component::text::TextView;
use gpui_component::{Icon, Sizable as _, Size, h_flex, v_flex};
use nacho_contracts::ui::{DiffLine, DiffLineKind, TextSize, UiNode, UiTone};

use crate::theme::NachoPalette;
use crate::ui_renderer::{RenderCtx, tone_badge_colors, tone_dot_color, tone_fg};

pub fn render_content_node(rctx: &mut RenderCtx<'_, '_>, node: &UiNode) -> AnyElement {
    let palette = rctx.palette;
    match node {
        UiNode::Text { value, tone, bold } => render_text(value, *tone, *bold, palette),
        UiNode::RichText { .. } => render_rich_text(node, palette),
        UiNode::Markdown { id, content } => render_markdown(id, content),
        UiNode::Icon { name, size, tone } => render_icon(name, *size, *tone, palette),
        UiNode::Avatar {
            asset,
            size,
            rounded,
        } => render_avatar(rctx, asset, *size, *rounded),
        UiNode::StatusDot { tone, size } => render_status_dot(*tone, *size, palette),
        UiNode::Badge { label, tone } => render_badge(label, *tone, palette),
        UiNode::Code { value, language } => render_code(value, language.as_deref(), palette),
        UiNode::DiffView {
            path,
            additions,
            deletions,
            lines,
        } => render_diff_view(path, *additions, *deletions, lines, palette),
        UiNode::KeyValue { key, value } => render_key_value(key, value, palette),
        UiNode::Progress { value, max, label } => {
            render_progress(*value, *max, label.as_deref(), palette)
        }
        UiNode::Spinner { label, size } => render_spinner(label.as_deref(), *size, palette),
        _ => div().into_any_element(),
    }
}

fn render_text(value: &str, tone: UiTone, bold: bool, palette: NachoPalette) -> AnyElement {
    let mut el = div().min_w_0().text_xs().text_color(tone_fg(tone, palette));
    if bold {
        el = el.font_weight(FontWeight::SEMIBOLD);
    }
    el.child(value.to_owned()).into_any_element()
}

fn render_rich_text(node: &UiNode, palette: NachoPalette) -> AnyElement {
    let UiNode::RichText {
        value,
        size,
        tone,
        bold,
        mono,
    } = node
    else {
        return div().into_any_element();
    };
    let mut el = div().min_w_0().text_color(tone_fg(*tone, palette));
    el = match size {
        TextSize::Xs => el.text_xs(),
        TextSize::Sm => el.text_sm(),
        TextSize::Base => el.text_base(),
        TextSize::Lg => el.text_lg(),
        TextSize::Xl => el.text_2xl(),
    };
    if *bold {
        el = el.font_weight(if matches!(size, TextSize::Xl) {
            FontWeight::BOLD
        } else {
            FontWeight::SEMIBOLD
        });
    }
    if *mono {
        el = el.font_family("monospace");
    }
    el.child(value.clone()).into_any_element()
}

fn render_markdown(id: &str, content: &str) -> AnyElement {
    div()
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .child(
            TextView::markdown(
                SharedString::from(format!("md-{id}")),
                content.to_owned(),
            )
            .selectable(true),
        )
        .into_any_element()
}

fn render_icon(
    name: &str,
    size: Option<u16>,
    tone: UiTone,
    palette: NachoPalette,
) -> AnyElement {
    let px_size = px(f32::from(size.unwrap_or(16)));
    Icon::empty()
        .path(format!("icons/{name}.svg"))
        .size(px_size)
        .text_color(tone_fg(tone, palette))
        .into_any_element()
}

fn render_avatar(
    rctx: &RenderCtx<'_, '_>,
    _asset: &str,
    size: Option<u16>,
    rounded: Option<u16>,
) -> AnyElement {
    let raw_size = size.unwrap_or(24);
    let px_size = px(f32::from(raw_size));
    let px_round = px(f32::from(rounded.unwrap_or(if raw_size >= 40 { 14 } else { 8 })));
    let avatar = img(rctx.app.logo_image.clone())
        .size(px_size)
        .rounded(px_round)
        .flex_shrink_0();
    if raw_size >= 40 {
        div()
            .p_1()
            .rounded(px(f32::from(rounded.unwrap_or(16))))
            .bg(rctx.palette.accent_soft)
            .border_1()
            .border_color(rctx.palette.border)
            .shadow_md()
            .flex_shrink_0()
            .child(avatar)
            .into_any_element()
    } else {
        avatar.into_any_element()
    }
}

fn render_status_dot(tone: UiTone, size: Option<u16>, palette: NachoPalette) -> AnyElement {
    let px_size = px(f32::from(size.unwrap_or(8)));
    div()
        .size(px_size)
        .rounded(px(99.))
        .flex_shrink_0()
        .bg(tone_dot_color(tone, palette))
        .into_any_element()
}

fn render_badge(label: &str, tone: UiTone, palette: NachoPalette) -> AnyElement {
    let (fg, bg) = tone_badge_colors(tone, palette);
    div()
        .flex_shrink_0()
        .px_2()
        .py_0p5()
        .rounded(px(99.))
        .bg(bg)
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(fg)
        .child(label.to_owned())
        .into_any_element()
}

fn render_code(value: &str, language: Option<&str>, palette: NachoPalette) -> AnyElement {
    let mut box_el = v_flex()
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .gap_1()
        .p_2p5()
        .rounded(px(palette.radius))
        .bg(palette.code_bg)
        .border_1()
        .border_color(palette.border);
    if let Some(lang) = language.filter(|l| !l.trim().is_empty()) {
        box_el = box_el.child(
            div()
                .text_xs()
                .font_family("monospace")
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette.muted)
                .child(lang.to_owned()),
        );
    }
    box_el
        .child(
            div()
                .w_full()
                .min_w_0()
                .font_family("monospace")
                .text_xs()
                .text_color(palette.text)
                .child(value.to_owned()),
        )
        .into_any_element()
}

fn render_diff_view(
    path: &str,
    additions: u32,
    deletions: u32,
    lines: &[DiffLine],
    palette: NachoPalette,
) -> AnyElement {
    let header = render_diff_header(path, additions, deletions, palette);
    let rows: Vec<AnyElement> = lines
        .iter()
        .map(|line| render_diff_line(line, palette))
        .collect();

    v_flex()
        .w_full()
        .min_w_0()
        .rounded(px(palette.radius))
        .border_1()
        .border_color(palette.border)
        .overflow_hidden()
        .child(header)
        .child(
            v_flex()
                .w_full()
                .min_w_0()
                .py_1()
                .bg(palette.code_bg)
                .children(rows),
        )
        .into_any_element()
}

fn render_diff_header(
    path: &str,
    additions: u32,
    deletions: u32,
    palette: NachoPalette,
) -> AnyElement {
    let left = h_flex()
        .items_center()
        .gap_2()
        .min_w_0()
        .child(
            Icon::empty()
                .path("icons/file-code.svg")
                .size(px(14.))
                .text_color(palette.muted),
        )
        .child(
            div()
                .text_xs()
                .font_family("monospace")
                .text_color(palette.text)
                .truncate()
                .child(path.to_owned()),
        );
    let right = h_flex()
        .items_center()
        .gap_2()
        .flex_shrink_0()
        .child(
            div()
                .text_xs()
                .font_family("monospace")
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette.active_fg)
                .child(format!("+{additions}")),
        )
        .child(
            div()
                .text_xs()
                .font_family("monospace")
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette.failed_fg)
                .child(format!("-{deletions}")),
        );
    h_flex()
        .items_center()
        .justify_between()
        .gap_3()
        .px_3()
        .py_2()
        .bg(palette.panel)
        .border_b_1()
        .border_color(palette.border)
        .child(left)
        .child(right)
        .into_any_element()
}

fn diff_line_style(kind: DiffLineKind, palette: NachoPalette) -> (Hsla, Hsla, &'static str, Hsla, Hsla) {
    match kind {
        DiffLineKind::Add => (
            palette.active_fg,
            rgba(0x10B98118).into(),
            "+",
            palette.active_fg,
            palette.text,
        ),
        DiffLineKind::Remove => (
            palette.failed_fg,
            rgba(0xF43F5E18).into(),
            "-",
            palette.failed_fg,
            palette.text,
        ),
        DiffLineKind::Context => (
            gpui::transparent_black(),
            gpui::transparent_black(),
            " ",
            palette.muted,
            palette.muted,
        ),
    }
}

fn render_diff_line(line: &DiffLine, palette: NachoPalette) -> AnyElement {
    let (gutter, row_bg, sigil, sigil_fg, text_fg) = diff_line_style(line.kind, palette);
    let line_no = line.line_no.map(|n| n.to_string()).unwrap_or_default();

    h_flex()
        .w_full()
        .items_start()
        .gap_2()
        .pr_3()
        .py_0p5()
        .bg(row_bg)
        .border_l(px(2.))
        .border_color(gutter)
        .child(
            div()
                .w(px(40.))
                .flex_shrink_0()
                .text_right()
                .font_family("monospace")
                .text_xs()
                .text_color(palette.muted)
                .child(line_no),
        )
        .child(
            div()
                .font_family("monospace")
                .text_xs()
                .text_color(sigil_fg)
                .flex_shrink_0()
                .child(sigil),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .font_family("monospace")
                .text_xs()
                .text_color(text_fg)
                .child(line.text.clone()),
        )
        .into_any_element()
}

fn render_key_value(key: &str, value: &str, palette: NachoPalette) -> AnyElement {
    h_flex()
        .items_center()
        .justify_between()
        .gap_3()
        .w_full()
        .child(div().text_xs().text_color(palette.muted).child(key.to_owned()))
        .child(
            div()
                .text_xs()
                .font_family("monospace")
                .text_color(palette.text)
                .child(value.to_owned()),
        )
        .into_any_element()
}

fn render_progress(
    value: u32,
    max: u32,
    label: Option<&str>,
    palette: NachoPalette,
) -> AnyElement {
    let ratio = if max == 0 {
        0.0
    } else {
        (f64::from(value) / f64::from(max)).clamp(0.0, 1.0) as f32
    };
    let header_left = label.unwrap_or("Progress").to_owned();
    let header_right = format!("{value}/{max}");
    v_flex()
        .gap_1()
        .w_full()
        .child(
            h_flex()
                .items_center()
                .justify_between()
                .child(div().text_xs().text_color(palette.muted).child(header_left))
                .child(
                    div()
                        .text_xs()
                        .font_family("monospace")
                        .text_color(palette.muted)
                        .child(header_right),
                ),
        )
        .child(
            div()
                .w_full()
                .h(px(6.))
                .rounded(px(99.))
                .bg(palette.card)
                .border_1()
                .border_color(palette.border)
                .overflow_hidden()
                .child(div().h_full().w(relative(ratio)).bg(palette.accent)),
        )
        .into_any_element()
}

fn render_spinner(label: Option<&str>, size: Option<u16>, palette: NachoPalette) -> AnyElement {
    let spinner_size = size.map_or(Size::Small, |sz| Size::Size(px(f32::from(sz.max(10)))));
    let spinner = Spinner::new().with_size(spinner_size).color(palette.accent);
    let mut row = h_flex().items_center().gap_2().child(spinner);
    if let Some(text) = label.filter(|l| !l.trim().is_empty()) {
        row = row.child(
            div()
                .text_xs()
                .text_color(palette.muted)
                .child(text.to_owned()),
        );
    }
    row.into_any_element()
}

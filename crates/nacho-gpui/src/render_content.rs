use gpui::{
    AnyElement, FontWeight, HighlightStyle, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, StyleRefinement,
    Styled as _, div, img, prelude::FluentBuilder as _, px, relative, rems, rgba,
};
use gpui_component::text::{TextView, TextViewStyle};
use gpui_component::{Icon, h_flex, v_flex};
use nacho_contracts::ui::{
    AnimationEasing, AnimationKind, AnimationSpec, DiffLine, DiffLineKind, FontWeightSpec,
    TextSize, UiNode, UiTone,
};

use crate::render_anim::{
    SpinnerColors, apply_animation, mount_spinner_leaf_colored,
};
use crate::render_layout::responsive::Viewport;
use crate::theme::{NachoPalette, ui_mono};
use crate::ui_renderer::{RenderCtx, tone_badge_colors, tone_dot_color, tone_fg};

pub fn render_content_node(rctx: &mut RenderCtx<'_, '_>, node: &UiNode, path: &str) -> AnyElement {
    let palette = rctx.palette;
    match node {
        UiNode::Text { .. } | UiNode::RichText { .. } => {
            responsive_text(node, text_color(node, palette), rctx.viewport())
        }
        UiNode::SelectableText {
            id,
            value,
            size,
            tone,
        } => render_selectable_text(rctx, id, value, *size, *tone),
        UiNode::Markdown {
            id,
            content,
            stream_smooth,
        } => render_markdown(rctx, id, content, *stream_smooth),
        UiNode::Icon {
            name,
            size,
            tone,
            color,
        } => render_icon(name, *size, *tone, color.as_deref(), palette),
        UiNode::Image { .. } => crate::remote_image::render_image_node(rctx, node, None, ""),
        UiNode::Avatar {
            asset,
            size,
            rounded,
        } => render_avatar(rctx, asset, *size, *rounded),
        UiNode::StatusDot { tone, size } => render_status_dot(*tone, *size, palette),
        UiNode::Badge { label, tone } => render_badge(label, *tone, palette),
        UiNode::Code { value, language } => render_code(rctx, path, value, language.as_deref()),
        UiNode::DiffView {
            path,
            additions,
            deletions,
            lines,
        } => render_diff_view(
            path,
            (*additions, *deletions),
            lines,
            palette,
            rctx.viewport().tight(),
        ),
        UiNode::KeyValue { key, value } => render_key_value(key, value, palette),
        UiNode::Canvas { .. } => crate::render_canvas::render_canvas(rctx, node, path),
        UiNode::Progress { .. } => render_progress(node, palette),
        UiNode::Spinner { label, size } => {
            render_spinner(rctx, path, label.as_deref(), *size, palette)
        }
        UiNode::ImageGallery {
            id,
            images,
            thumb_size,
        } => crate::media::render_image_gallery(rctx, id, images, *thumb_size),
        _ => div().into_any_element(),
    }
}

pub fn text_color(node: &UiNode, palette: NachoPalette) -> Hsla {
    match node {
        UiNode::Text { tone, .. } => tone_fg(*tone, palette),
        UiNode::RichText { tone, color, .. } => color
            .as_deref()
            .and_then(crate::theme::parse_hex_color)
            .unwrap_or_else(|| tone_fg(*tone, palette)),
        _ => palette.text,
    }
}

fn responsive_text(node: &UiNode, fg: Hsla, viewport: Viewport) -> AnyElement {
    let mut text = text_element(node, fg);
    let limit = (viewport.width * 0.08).max(24.);
    if viewport.tight()
        && let UiNode::RichText {
            size_px: Some(size),
            ..
        } = node
        && f32::from(*size) > limit
    {
        text = text.text_size(px(limit)).line_height(px(limit * 1.35));
    }
    text.into_any_element()
}

pub fn text_element(node: &UiNode, fg: Hsla) -> gpui::Div {
    let UiNode::Text { value, bold, .. } = node else {
        return render_rich_text(node, fg);
    };
    let mut el = div().min_w_0().text_xs().text_color(fg);
    if *bold {
        el = el.font_weight(FontWeight::SEMIBOLD);
    }
    el.child(value.clone())
}

fn render_rich_text(node: &UiNode, fg: Hsla) -> gpui::Div {
    let UiNode::RichText {
        value,
        size,
        bold,
        mono,
        truncate,
        size_px,
        weight,
        ..
    } = node
    else {
        return div();
    };
    let mut el = div().min_w_0().text_color(fg);
    el = if let Some(custom_px) = size_px {
        let px_val = f32::from(*custom_px).clamp(8.0, 96.0);
        el.text_size(px(px_val)).line_height(px(px_val * 1.35))
    } else {
        match size {
            TextSize::Xs => el.text_size(px(12.)).line_height(px(16.)),
            TextSize::Sm => el.text_size(px(13.)).line_height(px(18.)),
            TextSize::Base => el.text_size(px(14.)).line_height(px(20.)),
            TextSize::Lg => el.text_size(px(18.)).line_height(px(24.)),
            TextSize::Xl => el.text_size(px(28.)).line_height(px(34.)),
        }
    };
    if let Some(spec) = weight {
        el = el.font_weight(match spec {
            FontWeightSpec::Normal => FontWeight::NORMAL,
            FontWeightSpec::Medium => FontWeight::MEDIUM,
            FontWeightSpec::Semibold => FontWeight::SEMIBOLD,
            FontWeightSpec::Bold => FontWeight::BOLD,
        });
    } else if *bold {
        el = el.font_weight(if matches!(size, TextSize::Xl) {
            FontWeight::MEDIUM
        } else {
            FontWeight::SEMIBOLD
        });
    }
    if *mono {
        el = el.font_family(ui_mono());
    }
    if *truncate {
        el = el.truncate();
    }
    el.child(value.clone())
}

fn render_selectable_text(
    rctx: &mut RenderCtx<'_, '_>,
    id: &str,
    value: &str,
    size: TextSize,
    tone: UiTone,
) -> AnyElement {
    let mut el = div().min_w_0().text_color(tone_fg(tone, rctx.palette));
    el = match size {
        TextSize::Xs => el.text_size(px(12.)).line_height(px(17.)),
        TextSize::Sm => el.text_size(px(13.)).line_height(px(19.)),
        TextSize::Base => el.text_size(px(13.5)).line_height(px(20.5)),
        TextSize::Lg => el.text_size(px(17.)).line_height(px(23.)),
        TextSize::Xl => el.text_size(px(26.)).line_height(px(32.)),
    };
    let state = rctx.app.cached_text_view(id, value, false, rctx.cx);
    el.child(TextView::new(&state).selectable(true))
        .into_any_element()
}

pub fn escape_plain_html(text: &str) -> std::borrow::Cow<'_, str> {
    if !text
        .bytes()
        .any(|b| matches!(b, b'&' | b'<' | b'>' | b'\n' | b'\r'))
    {
        return std::borrow::Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len() + 16);
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\n' => out.push_str("<br/>"),
            '\r' => {}
            other => out.push(other),
        }
    }
    std::borrow::Cow::Owned(out)
}

pub fn build_markdown_style(palette: NachoPalette) -> TextViewStyle {
    let mut code_block = StyleRefinement::default();
    code_block.padding.top = Some(px(42.).into());
    code_block.text.font_size = Some(px(14.).into());
    code_block.text.line_height = Some(px(21.).into());
    let inline_code = HighlightStyle {
        background_color: Some(palette.code_bg),
        ..HighlightStyle::default()
    };
    TextViewStyle {
        paragraph_gap: rems(0.55),
        heading_base_font_size: px(15.),
        is_dark: palette.canvas.l < 0.5,
        ..TextViewStyle::default()
    }
    .heading_font_size(|level, _| match level {
        1 => px(17.),
        2 => px(15.5),
        3 => px(14.5),
        _ => px(13.5),
    })
    .code_block(code_block)
    .inline_code(inline_code)
}

fn render_markdown(
    rctx: &mut RenderCtx<'_, '_>,
    id: &str,
    content: &str,
    _stream_smooth: bool,
) -> AnyElement {
    let view = rctx.cx.weak_entity();
    let palette = rctx.palette;
    let tight = rctx.viewport().tight();
    let mut style = rctx.app.markdown_style.clone();
    if tight {
        style.code_block.overflow.x = Some(gpui::Overflow::Scroll);
        style.code_block.text.white_space = Some(gpui::WhiteSpace::Nowrap);
        style.code_block.padding.top = Some(px(52.).into());
        style.table.overflow.x = Some(gpui::Overflow::Scroll);
    }
    let state = rctx.app.cached_text_view(id, content, true, rctx.cx);
    div()
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .text_size(px(15.))
        .line_height(px(24.))
        .text_color(rctx.palette.text)
        .child(
            TextView::new(&state)
                .image_source(crate::remote_image::markdown_images(&rctx.app.runtime))
                .style(style)
                .selectable(true)
                .stream_fade(false)
                .code_block_actions(move |block, _, _| {
                    fence_actions(
                        view.clone(),
                        "copy".into(),
                        block.lang(),
                        block.code(),
                        (palette, tight),
                    )
                }),
        )
        .into_any_element()
}

fn render_icon(
    name: &str,
    size: Option<u16>,
    tone: UiTone,
    color: Option<&str>,
    palette: NachoPalette,
) -> AnyElement {
    let fg = color
        .and_then(crate::theme::parse_hex_color)
        .unwrap_or_else(|| tone_fg(tone, palette));
    crate::render_controls::render_ui_icon(name, f32::from(size.unwrap_or(16)), fg)
}

fn render_avatar(
    rctx: &RenderCtx<'_, '_>,
    _asset: &str,
    size: Option<u16>,
    rounded: Option<u16>,
) -> AnyElement {
    let raw_size = size.unwrap_or(24);
    let px_size = px(f32::from(raw_size));
    let px_round = px(f32::from(rounded.unwrap_or(if raw_size >= 40 { 12 } else { 6 })));
    img(rctx.app.logo_image.clone())
        .size(px_size)
        .rounded(px_round)
        .flex_shrink_0()
        .into_any_element()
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
        .px_1p5()
        .py_0p5()
        .rounded(px(5.))
        .bg(bg)
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(fg)
        .child(label.to_owned())
        .into_any_element()
}

fn fence_actions(
    view: gpui::WeakEntity<crate::app::NachoApp>,
    id: SharedString,
    language: Option<SharedString>,
    code: SharedString,
    (palette, tight): (NachoPalette, bool),
) -> impl IntoElement {
    h_flex()
        .items_center()
        .gap_2()
        .text_xs()
        .text_color(palette.muted)
        .child(
            div()
                .max_w(px(96.))
                .truncate()
                .child(language.unwrap_or_else(|| "Code".into())),
        )
        .child(
            h_flex()
                .id(id)
                .focusable()
                .tab_stop(true)
                .cursor_pointer()
                .focus_visible(move |s| s.shadow(vec![palette.ring()]))
                .rounded(px(6.))
                .px_2()
                .h(px(if tight { 40. } else { 28. }))
                .gap_1()
                .text_color(palette.text)
                .hover(move |s| s.bg(palette.hover))
                .active(move |s| s.bg(palette.pressed))
                .child(
                    Icon::empty()
                        .path(crate::assets::resolve_icon_path("copy"))
                        .size(px(14.)),
                )
                .child("Copy")
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    let _ = view.update(cx, |this, cx| this.copy_text(&code, cx));
                }),
        )
}

fn render_code(
    rctx: &mut RenderCtx<'_, '_>,
    path: &str,
    value: &str,
    language: Option<&str>,
) -> AnyElement {
    let palette = rctx.palette;
    let state = rctx
        .app
        .cached_text_view(&format!("code-{path}"), value, false, rctx.cx);
    let actions = fence_actions(
        rctx.cx.weak_entity(),
        format!("copy-{path}").into(),
        language.map(|l| l.to_owned().into()),
        value.to_owned().into(),
        (palette, rctx.viewport().tight()),
    );
    v_flex()
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .gap_1()
        .p_2p5()
        .rounded(px(palette.radius))
        .bg(palette.code_bg)
        .child(h_flex().justify_end().child(actions))
        .child(
            div()
                .w_full()
                .min_w_0()
                .font_family(ui_mono())
                .text_size(px(14.))
                .line_height(px(21.))
                .text_color(palette.text)
                .child(TextView::new(&state).selectable(true)),
        )
        .into_any_element()
}

fn render_diff_view(
    path: &str,
    (additions, deletions): (u32, u32),
    lines: &[DiffLine],
    palette: NachoPalette,
    tight: bool,
) -> AnyElement {
    let header = render_diff_header(path, additions, deletions, palette, tight);
    let rows: Vec<AnyElement> = lines
        .iter()
        .map(|line| render_diff_line(line, palette, tight))
        .collect();

    v_flex()
        .w_full()
        .min_w_0()
        .rounded(px(palette.radius))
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
    tight: bool,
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
                .font_family(ui_mono())
                .text_color(palette.text)
                .truncate()
                .when(tight, |el| el.min_w_0().text_ellipsis_middle())
                .child(path.to_owned()),
        );
    let right = h_flex()
        .items_center()
        .gap_2()
        .flex_shrink_0()
        .child(
            div()
                .text_xs()
                .font_family(ui_mono())
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette.active_fg)
                .child(format!("+{additions}")),
        )
        .child(
            div()
                .text_xs()
                .font_family(ui_mono())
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
        .border_color(palette.hairline_soft)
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

fn render_diff_line(line: &DiffLine, palette: NachoPalette, tight: bool) -> AnyElement {
    let (gutter, row_bg, sigil, sigil_fg, text_fg) = diff_line_style(line.kind, palette);
    let line_no = line.line_no.map(|n| n.to_string()).unwrap_or_default();

    h_flex()
        .w_full()
        .items_start()
        .gap_2()
        .pr_3()
        .when(tight, |el| el.gap_1().pr_1())
        .py_0p5()
        .bg(row_bg)
        .border_l(px(2.))
        .border_color(gutter)
        .child(
            div()
                .w(px(40.))
                .flex_shrink_0()
                .text_right()
                .font_family(ui_mono())
                .text_xs()
                .text_color(palette.muted)
                .child(line_no),
        )
        .child(
            div()
                .font_family(ui_mono())
                .text_xs()
                .text_color(sigil_fg)
                .flex_shrink_0()
                .child(sigil),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .font_family(ui_mono())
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
                .font_family(ui_mono())
                .text_color(palette.text)
                .child(value.to_owned()),
        )
        .into_any_element()
}

fn progress_fill(tone: UiTone, palette: NachoPalette) -> Hsla {
    match tone {
        UiTone::Default => palette.accent,
        other => tone_dot_color(other, palette),
    }
}

struct ProgressTrackSpec {
    ratio: f32,
    marker_ratio: Option<f32>,
    fill_color: Hsla,
    compact: bool,
}

fn progress_track(spec: ProgressTrackSpec, palette: NachoPalette) -> AnyElement {
    let marked = spec.compact && spec.marker_ratio.is_some();
    let height = match (spec.compact, marked) {
        (_, true) => 18.,
        (true, _) => 4.,
        _ => 6.,
    };
    let mut track = div()
        .w_full()
        .h(px(height))
        .rounded(px(if marked { 5. } else { 99. }))
        .overflow_hidden();
    let mut fill = div().h_full().w(relative(spec.ratio)).bg(spec.fill_color);
    if marked {
        let tint = Hsla {
            a: 0.28,
            ..spec.fill_color
        };
        track = track.bg(gpui::pattern_slash(tint, 1., 5.));
        fill = fill.rounded(px(4.));
    } else {
        track = track.bg(palette.code_bg);
    }
    let track = track.child(fill);
    let Some(marker_ratio) = spec.marker_ratio else {
        return track.into_any_element();
    };
    let gap = if marked { 3. } else { 2. };
    let tick = div()
        .absolute()
        .top(px(-2.))
        .left(relative(marker_ratio))
        .ml(px(-gap))
        .w(px(gap * 2.))
        .h(px(height + 4.))
        .bg(palette.card)
        .flex()
        .justify_center()
        .child(div().w(px(2.)).h_full().rounded(px(1.)).bg(palette.text));
    div()
        .relative()
        .w_full()
        .child(track)
        .child(tick)
        .into_any_element()
}

fn render_progress(node: &UiNode, palette: NachoPalette) -> AnyElement {
    let UiNode::Progress {
        value,
        max,
        label,
        tone,
        compact,
        marker,
        color,
    } = node
    else {
        return div().into_any_element();
    };
    let ratio = if *max == 0 {
        0.0
    } else {
        (f64::from(*value) / f64::from(*max)).clamp(0.0, 1.0) as f32
    };
    let marker_ratio = marker
        .filter(|_| *max > 0)
        .map(|m| (f64::from(m) / f64::from(*max)).clamp(0.0, 1.0) as f32);
    let fill_color = color
        .as_deref()
        .and_then(crate::theme::parse_hex_color)
        .unwrap_or_else(|| progress_fill(*tone, palette));
    let track = progress_track(
        ProgressTrackSpec {
            ratio,
            marker_ratio,
            fill_color,
            compact: *compact,
        },
        palette,
    );
    if *compact {
        return track;
    }
    let header_left = label.as_deref().unwrap_or("Progress").to_owned();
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
                        .font_family(ui_mono())
                        .text_color(palette.muted)
                        .child(header_right),
                ),
        )
        .child(track)
        .into_any_element()
}

fn render_spinner(
    rctx: &mut RenderCtx<'_, '_>,
    path: &str,
    label: Option<&str>,
    size: Option<u16>,
    palette: NachoPalette,
) -> AnyElement {
    let icon_px = px(f32::from(size.unwrap_or(20).max(14)));
    let leaf = mount_spinner_leaf_colored(
        rctx,
        SharedString::from(format!("spinner-leaf-{path}")),
        icon_px,
        label,
        SpinnerColors {
            label: palette.muted,
            highlight: palette.text,
        },
    );
    if rctx.virtual_row.is_some() {
        return leaf;
    }
    let fade = AnimationSpec {
        kind: AnimationKind::FadeIn,
        duration_ms: 160,
        easing: AnimationEasing::EaseOut,
        repeat: false,
        live: true,
    };
    apply_animation(
        div().flex_shrink_0().child(leaf),
        SharedString::from(format!("spin-row-{path}")),
        Some(&fade),
    )
}

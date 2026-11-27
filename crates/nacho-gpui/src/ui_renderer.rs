use gpui::{
    AnyElement, Context, FontWeight, IntoElement, ParentElement as _, SharedString, Styled as _,
    div, px, relative,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::{Sizable as _, Size, h_flex, v_flex};
use nacho_contracts::ui::{UiActionReq, UiNode, UiSurface, UiTone};

use crate::app::NachoApp;
use crate::theme::NachoPalette;

#[derive(Clone, Copy)]
struct RenderCtx<'a> {
    surface: &'a UiSurface,
    palette: NachoPalette,
}

pub fn render_ui_surface(
    surface: &UiSurface,
    palette: NachoPalette,
    cx: &mut Context<NachoApp>,
) -> AnyElement {
    render_ui_node(surface, &surface.root, &surface.id, palette, cx)
}

pub fn render_ui_node(
    surface: &UiSurface,
    node: &UiNode,
    path: &str,
    palette: NachoPalette,
    cx: &mut Context<NachoApp>,
) -> AnyElement {
    let rctx = RenderCtx { surface, palette };
    render_node_with_ctx(rctx, node, path, cx)
}

fn render_node_with_ctx(
    rctx: RenderCtx<'_>,
    node: &UiNode,
    path: &str,
    cx: &mut Context<NachoApp>,
) -> AnyElement {
    match node {
        UiNode::Column { gap, children } => render_column(rctx, *gap, children, path, cx),
        UiNode::Row { gap, children } => render_row(rctx, *gap, children, path, cx),
        UiNode::Card { .. } => render_card(rctx, node, path, cx),
        UiNode::Text { value, tone, bold } => render_text(value, *tone, *bold, rctx.palette),
        UiNode::Code { value, language } => {
            render_code(value, language.as_deref(), rctx.palette)
        }
        UiNode::Badge { label, tone } => render_badge(label, *tone, rctx.palette),
        UiNode::Button { .. } => render_button(rctx.surface, node, path, cx),
        UiNode::KeyValue { key, value } => render_key_value(key, value, rctx.palette),
        UiNode::Progress { value, max, label } => {
            render_progress(*value, *max, label.as_deref(), rctx.palette)
        }
        UiNode::Divider => div()
            .w_full()
            .h(px(1.))
            .bg(rctx.palette.border)
            .into_any_element(),
    }
}

fn render_column(
    rctx: RenderCtx<'_>,
    gap: u16,
    children: &[UiNode],
    path: &str,
    cx: &mut Context<NachoApp>,
) -> AnyElement {
    let mut rendered = Vec::with_capacity(children.len());
    for (idx, child) in children.iter().enumerate() {
        let child_path = format!("{path}-c{idx}");
        rendered.push(render_node_with_ctx(rctx, child, &child_path, cx));
    }
    v_flex()
        .gap(px(f32::from(gap)))
        .children(rendered)
        .into_any_element()
}

fn render_row(
    rctx: RenderCtx<'_>,
    gap: u16,
    children: &[UiNode],
    path: &str,
    cx: &mut Context<NachoApp>,
) -> AnyElement {
    let mut rendered = Vec::with_capacity(children.len());
    for (idx, child) in children.iter().enumerate() {
        let child_path = format!("{path}-r{idx}");
        rendered.push(render_node_with_ctx(rctx, child, &child_path, cx));
    }
    h_flex()
        .flex_wrap()
        .items_center()
        .gap(px(f32::from(gap)))
        .children(rendered)
        .into_any_element()
}

fn render_card(
    rctx: RenderCtx<'_>,
    node: &UiNode,
    path: &str,
    cx: &mut Context<NachoApp>,
) -> AnyElement {
    let UiNode::Card {
        title,
        tone,
        children,
    } = node
    else {
        return div().into_any_element();
    };
    let (bg, border, title_fg) = tone_card_colors(*tone, rctx.palette);
    let mut rendered = Vec::with_capacity(children.len());
    for (idx, child) in children.iter().enumerate() {
        let child_path = format!("{path}-k{idx}");
        rendered.push(render_node_with_ctx(rctx, child, &child_path, cx));
    }
    let mut card = v_flex()
        .gap_2()
        .p_3()
        .rounded(px(rctx.palette.radius))
        .bg(bg)
        .border_1()
        .border_color(border);
    if let Some(text) = title.as_deref().filter(|t| !t.trim().is_empty()) {
        card = card.child(
            div()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(title_fg)
                .child(text.to_owned()),
        );
    }
    card.children(rendered).into_any_element()
}

fn render_text(value: &str, tone: UiTone, bold: bool, palette: NachoPalette) -> AnyElement {
    let mut el = div().text_xs().text_color(tone_fg(tone, palette));
    if bold {
        el = el.font_weight(FontWeight::SEMIBOLD);
    }
    el.child(value.to_owned()).into_any_element()
}

fn render_code(value: &str, language: Option<&str>, palette: NachoPalette) -> AnyElement {
    let mut box_el = v_flex()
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
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette.muted)
                .child(lang.to_owned()),
        );
    }
    box_el
        .child(
            div()
                .font_family("DejaVu Sans Mono")
                .text_xs()
                .text_color(palette.text)
                .child(value.to_owned()),
        )
        .into_any_element()
}

fn render_badge(label: &str, tone: UiTone, palette: NachoPalette) -> AnyElement {
    let (fg, bg) = tone_badge_colors(tone, palette);
    div()
        .px_2()
        .py_0p5()
        .rounded(px(99.))
        .bg(bg)
        .border_1()
        .border_color(palette.border)
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(fg)
        .child(label.to_owned())
        .into_any_element()
}

fn render_button(
    surface: &UiSurface,
    node: &UiNode,
    path: &str,
    cx: &mut Context<NachoApp>,
) -> AnyElement {
    let UiNode::Button {
        label,
        action_id,
        tone,
        payload,
    } = node
    else {
        return div().into_any_element();
    };
    let req = UiActionReq {
        surface_id: surface.id.clone(),
        plugin_id: surface.plugin_id.clone(),
        service: surface.service.clone(),
        action_id: action_id.clone(),
        payload: payload.clone(),
    };
    let btn = Button::new(SharedString::from(format!("ui-btn-{path}-{action_id}")))
        .compact()
        .with_size(Size::Small)
        .label(label.clone());
    let styled = match tone {
        UiTone::Accent => btn.primary(),
        UiTone::Danger => btn.danger(),
        UiTone::Muted => btn.ghost(),
        UiTone::Default | UiTone::Success | UiTone::Warning => btn.secondary(),
    };
    styled
        .on_click(cx.listener(move |this, _, _, cx| {
            this.dispatch_ui_action(req.clone(), cx);
        }))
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
                .font_family("DejaVu Sans Mono")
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
                        .font_family("DejaVu Sans Mono")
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

fn tone_fg(tone: UiTone, palette: NachoPalette) -> gpui::Hsla {
    match tone {
        UiTone::Default => palette.text,
        UiTone::Accent => palette.accent,
        UiTone::Muted => palette.muted,
        UiTone::Success => palette.active_fg,
        UiTone::Warning => palette.pending_fg,
        UiTone::Danger => palette.failed_fg,
    }
}

fn tone_badge_colors(tone: UiTone, palette: NachoPalette) -> (gpui::Hsla, gpui::Hsla) {
    match tone {
        UiTone::Default => (palette.text, palette.card),
        UiTone::Accent => (palette.accent, palette.accent_soft),
        UiTone::Muted => (palette.muted, palette.panel),
        UiTone::Success => (palette.active_fg, palette.active_bg),
        UiTone::Warning => (palette.pending_fg, palette.pending_bg),
        UiTone::Danger => (palette.failed_fg, palette.failed_bg),
    }
}

fn tone_card_colors(
    tone: UiTone,
    palette: NachoPalette,
) -> (gpui::Hsla, gpui::Hsla, gpui::Hsla) {
    match tone {
        UiTone::Default => (palette.panel, palette.border, palette.text),
        UiTone::Accent => (palette.accent_soft, palette.accent, palette.accent),
        UiTone::Muted => (palette.card, palette.border, palette.muted),
        UiTone::Success => (palette.active_bg, palette.active_fg, palette.active_fg),
        UiTone::Warning => (palette.pending_bg, palette.pending_fg, palette.pending_fg),
        UiTone::Danger => (palette.failed_bg, palette.failed_fg, palette.failed_fg),
    }
}

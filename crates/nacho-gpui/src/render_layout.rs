use gpui::{
    AnyElement, Context, Div, FontWeight, Hsla, InteractiveElement as _, IntoElement, MouseButton,
    MouseDownEvent, MouseMoveEvent, ParentElement as _, ScrollEvent, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled as _, WindowControlArea, div, px, relative, svg,
};
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::{h_flex, v_flex};
use nacho_contracts::ui::{
    Align, AnimationEasing, AnimationKind, AnimationSpec, Axis, BorderSide, DropdownItem, Justify,
    MenuDivider, NodeStyle, SurfaceBg, UiActionReq, UiNode, UiTone, WindowRegion,
};

use crate::app::{ContextMenuState, DragState, NachoApp, ScrollFollow};
use crate::assets::resolve_icon_path;
use crate::render_anim::apply_animation;
use crate::theme::NachoPalette;
use crate::ui_renderer::{RenderCtx, render_children, tone_card_colors};

pub fn render_layout_node(
    rctx: &mut RenderCtx<'_, '_>,
    node: &UiNode,
    path: &str,
) -> AnyElement {
    match node {
        UiNode::Box { style, children } => render_box(rctx, style, children, path),
        UiNode::Clickable { .. } => render_clickable(rctx, node, path),
        UiNode::Scroll {
            id,
            style,
            children,
        } => render_scroll(rctx, id, style, children, path),
        UiNode::SlotRef { .. } => div().into_any_element(),
        UiNode::Spacer => div().flex_1().into_any_element(),
        UiNode::Column { gap, children } => render_column(rctx, *gap, children, path),
        UiNode::Row { gap, children } => render_row(rctx, *gap, children, path),
        UiNode::Grid {
            columns,
            gap,
            children,
        } => render_grid(rctx, *columns, *gap, children, path),
        UiNode::Card {
            title,
            tone,
            children,
        } => render_card(rctx, title.as_deref(), *tone, children, path),
        UiNode::Divider => div()
            .w_full()
            .h(px(1.))
            .bg(rctx.palette.border)
            .into_any_element(),
        _ => div().into_any_element(),
    }
}

fn render_box(
    rctx: &mut RenderCtx<'_, '_>,
    style: &NodeStyle,
    children: &[UiNode],
    path: &str,
) -> AnyElement {
    let rendered = render_children(rctx, children, path, "b");
    let mut el = apply_node_style(div().flex().min_w_0(), style, rctx.palette);
    if style.width.is_some() || style.border.is_some() || style.radius.is_some() {
        el = el.overflow_hidden();
    }
    if style.width.is_none()
        && style.flex_grow.is_none()
        && style.justify == Some(Justify::Between)
    {
        el = el.w_full();
    }
    if let Some(group) = style.hover_group.as_deref() {
        el = el.group(SharedString::from(group.to_owned()));
    }
    if let Some(group) = style.reveal_on_hover_group.as_deref() {
        let group_name = SharedString::from(group.to_owned());
        el = el.opacity(0.0).group_hover(group_name, |s| s.opacity(1.0));
    }
    if style.window_region == WindowRegion::Drag {
        let drag_el = wrap_drag_region(rctx, el, path, rendered);
        let anim_key = style.hover_group.as_deref().unwrap_or(path);
        return apply_animation(
            drag_el,
            SharedString::from(format!("anim-box-{anim_key}")),
            style.animation.as_ref(),
        );
    }
    let el = el.children(rendered);
    let anim_key = style.hover_group.as_deref().unwrap_or(path);
    apply_animation(
        el,
        SharedString::from(format!("anim-box-{anim_key}")),
        style.animation.as_ref(),
    )
}

fn wrap_drag_region(
    rctx: &mut RenderCtx<'_, '_>,
    el: Div,
    path: &str,
    children: Vec<AnyElement>,
) -> Stateful<Div> {
    el.id(SharedString::from(format!("drag-{path}")))
        .window_control_area(WindowControlArea::Drag)
        .on_mouse_down(
            MouseButton::Left,
            rctx.cx.listener(|this, ev: &MouseDownEvent, window, _| {
                if window.default_prevented() {
                    this.window_drag = DragState::Idle;
                    return;
                }
                if ev.click_count == 2 {
                    this.window_drag = DragState::Idle;
                    window.zoom_window();
                    return;
                }
                this.window_drag = DragState::Armed;
            }),
        )
        .on_mouse_up(
            MouseButton::Left,
            rctx.cx.listener(|this, _, _, _| {
                this.window_drag = DragState::Idle;
            }),
        )
        .on_mouse_move(rctx.cx.listener(|this, ev: &MouseMoveEvent, window, cx| {
            if ev.pressed_button != Some(MouseButton::Left) {
                this.window_drag = DragState::Idle;
                return;
            }
            if this.window_drag == DragState::Armed {
                this.window_drag = DragState::Idle;
                cx.stop_active_drag(window);
                window.start_window_move();
            }
        }))
        .on_mouse_down(MouseButton::Right, |ev: &MouseDownEvent, window, _| {
            window.show_window_menu(ev.position);
        })
        .children(children)
}

fn apply_clickable_states(
    el: Stateful<Div>,
    active: bool,
    has_bg: bool,
    has_border: bool,
    palette: NachoPalette,
) -> Stateful<Div> {
    let base = if active && !has_bg {
        el.bg(palette.hover).border_1().border_color(palette.border_strong)
    } else if !has_border {
        el.border_1().border_color(gpui::transparent_black())
    } else {
        el
    };
    let hover_border = if active {
        palette.border_strong
    } else {
        palette.border
    };
    base.cursor_pointer()
        .hover(move |s| s.bg(palette.hover).border_color(hover_border))
        .active(move |s| s.bg(palette.pressed).border_color(palette.border_strong))
}

fn render_clickable(rctx: &mut RenderCtx<'_, '_>, node: &UiNode, path: &str) -> AnyElement {
    let UiNode::Clickable {
        id,
        style,
        active,
        service,
        plugin_id,
        action_id,
        payload,
        children,
        context_menu,
    } = node
    else {
        return div().into_any_element();
    };
    let palette = rctx.palette;
    let rendered = render_children(rctx, children, path, "k");
    let mut el = apply_node_style(
        div()
            .id(SharedString::from(format!("click-{id}-{path}")))
            .flex()
            .w_full()
            .min_w_0(),
        style,
        palette,
    );
    if style.border.is_some() || style.radius.is_some() || style.width.is_some() {
        el = el.overflow_hidden();
    }
    if let Some(group) = style.hover_group.as_deref() {
        el = el.group(SharedString::from(group.to_owned()));
    }
    if let Some(group) = style.reveal_on_hover_group.as_deref() {
        let group_name = SharedString::from(group.to_owned());
        el = el.opacity(0.0).group_hover(group_name, |s| s.opacity(1.0));
    }
    let req = UiActionReq {
        surface_id: id.clone(),
        plugin_id: plugin_id.clone(),
        service: service.clone(),
        action_id: action_id.clone(),
        payload: payload.clone(),
    };
    let el = apply_clickable_states(el, *active, style.bg.is_some(), style.border.is_some(), palette)
        .on_click(rctx.cx.listener(move |this, _, _, cx| {
            this.close_context_menu(cx);
            this.dispatch_ui_action(req.clone(), cx);
        }));
    let el = bind_context_menu(rctx, el, id, context_menu).children(rendered);
    apply_animation(
        el,
        SharedString::from(format!("anim-click-{id}-{path}")),
        style.animation.as_ref(),
    )
}

fn bind_context_menu(
    rctx: &mut RenderCtx<'_, '_>,
    el: Stateful<Div>,
    id: &str,
    items: &[DropdownItem],
) -> Stateful<Div> {
    if items.is_empty() {
        return el;
    }
    let menu_id = id.to_owned();
    let menu_items = items.to_vec();
    el.on_mouse_down(
        MouseButton::Right,
        rctx.cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
            cx.stop_propagation();
            this.open_context_menu(menu_id.clone(), ev.position, menu_items.clone(), cx);
        }),
    )
}

pub fn render_context_menu_overlay(
    menu: &ContextMenuState,
    palette: NachoPalette,
    cx: &mut Context<NachoApp>,
) -> AnyElement {
    let mut rows = v_flex().gap(px(2.));
    for item in &menu.items {
        if item.divider == MenuDivider::Before {
            rows = rows.child(
                div()
                    .w_full()
                    .h(px(1.))
                    .my(px(3.))
                    .bg(palette.border),
            );
        }
        rows = rows.child(render_context_menu_item(&menu.id, item, palette, cx));
    }
    let card = div()
        .id("context-menu-card")
        .absolute()
        .left(menu.position.x)
        .top(menu.position.y)
        .min_w(px(208.))
        .max_w(px(280.))
        .p(px(5.))
        .rounded(px(10.))
        .bg(palette.card)
        .border_1()
        .border_color(palette.border_strong)
        .shadow_lg()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .child(rows);
    div()
        .id("context-menu-backdrop")
        .absolute()
        .inset_0()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, _, cx| this.close_context_menu(cx)),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(|this, _, _, cx| this.close_context_menu(cx)),
        )
        .child(card)
        .into_any_element()
}

fn render_context_menu_item(
    menu_id: &str,
    item: &DropdownItem,
    palette: NachoPalette,
    cx: &mut Context<NachoApp>,
) -> AnyElement {
    let fg = match item.tone {
        UiTone::Danger => palette.failed_fg,
        UiTone::Accent => palette.accent,
        UiTone::Success => palette.active_fg,
        UiTone::Warning => palette.pending_fg,
        UiTone::Muted => palette.muted,
        UiTone::Default => palette.text,
    };
    let req = UiActionReq {
        surface_id: menu_id.to_owned(),
        plugin_id: item.plugin_id.clone(),
        service: item.service.clone(),
        action_id: item.action_id.clone(),
        payload: item.payload.clone(),
    };
    let mut text_col = v_flex().min_w_0().flex_1().child(
        div()
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .text_color(fg)
            .truncate()
            .child(item.label.clone()),
    );
    if let Some(sub) = item.subtitle.as_deref() {
        text_col = text_col.child(
            div()
                .text_size(px(11.))
                .text_color(palette.muted)
                .truncate()
                .child(sub.to_owned()),
        );
    }
    let mut row = h_flex()
        .id(SharedString::from(format!("ctx-item-{}", item.id)))
        .w_full()
        .items_center()
        .gap(px(8.))
        .px(px(8.))
        .py(px(6.))
        .rounded(px(6.))
        .cursor_pointer()
        .hover(move |s| s.bg(palette.hover))
        .active(move |s| s.bg(palette.pressed))
        .on_click(cx.listener(move |this, _, _, cx| {
            this.close_context_menu(cx);
            this.dispatch_ui_action(req.clone(), cx);
        }));
    if let Some(icon) = item.icon.as_deref() {
        row = row.child(
            svg()
                .path(resolve_icon_path(icon))
                .size(px(13.))
                .text_color(fg)
                .flex_shrink_0(),
        );
    }
    row.child(text_col).into_any_element()
}

fn render_scroll(
    rctx: &mut RenderCtx<'_, '_>,
    id: &str,
    style: &NodeStyle,
    children: &[UiNode],
    path: &str,
) -> AnyElement {
    if id == "chat-scroll" {
        return render_chat_scroll(rctx, id, style, children, path);
    }
    let rendered = render_children(rctx, children, path, "s");
    let scroll_id = SharedString::from(format!("scroll-{id}"));
    let base: Stateful<Div> = div().id(SharedString::from(format!("scroll-inner-{id}-{path}")));
    let auto_height =
        style.flex_grow.is_none() && style.height.is_none() && !style.full_height;
    let bottom_pad = if auto_height {
        f32::from(style.padding_y.unwrap_or(10))
    } else {
        f32::from(style.padding_y.unwrap_or(0)).max(20.0)
    };
    let mut inner = apply_node_style(base.flex(), style, rctx.palette)
        .w_full()
        .min_h_0()
        .min_w_0()
        .pb(px(bottom_pad));
    if auto_height {
        inner = inner.h_auto();
    }
    let el = inner
        .overflow_y_scrollbar()
        .id(scroll_id)
        .children(rendered);
    apply_animation(
        el,
        SharedString::from(format!("anim-scroll-{id}-{path}")),
        style.animation.as_ref(),
    )
}

fn render_chat_scroll(
    rctx: &mut RenderCtx<'_, '_>,
    id: &str,
    style: &NodeStyle,
    children: &[UiNode],
    path: &str,
) -> AnyElement {
    let rendered = render_children(rctx, children, path, "s");
    let handle = rctx.app.scroll_handle_for(id);
    if rctx.app.chat_follow == ScrollFollow::Bottom {
        handle.scroll_to_bottom();
    }
    let wheel_handle = handle.clone();
    let bottom_pad = f32::from(style.padding_y.unwrap_or(0)).max(24.0);
    let inner = apply_node_style(div().flex(), style, rctx.palette)
        .w_full()
        .flex_none()
        .pb(px(bottom_pad))
        .children(rendered);
    let scroll_area = div()
        .id(SharedString::from(format!("scroll-{id}")))
        .size_full()
        .flex()
        .flex_col()
        .min_h_0()
        .min_w_0()
        .overflow_y_scroll()
        .track_scroll(&handle)
        .on_scroll(rctx.cx.listener(move |this, ev: &ScrollEvent, _, _| {
            let dy = ev.delta.pixel_delta(px(20.)).y;
            if dy > px(0.) {
                this.chat_follow = ScrollFollow::Manual;
            } else if dy < px(0.) {
                let dist = wheel_handle.offset().y + wheel_handle.max_offset().y;
                if dist <= px(48.) || wheel_handle.max_offset().y <= px(0.) {
                    this.chat_follow = ScrollFollow::Bottom;
                }
            }
        }))
        .child(inner);
    let wrapper = div()
        .relative()
        .flex()
        .flex_col()
        .flex_1()
        .w_full()
        .min_h_0()
        .min_w_0()
        .overflow_hidden()
        .child(scroll_area)
        .vertical_scrollbar(&handle);
    apply_animation(
        wrapper,
        SharedString::from(format!("anim-scroll-{id}-{path}")),
        style.animation.as_ref(),
    )
}

fn render_column(
    rctx: &mut RenderCtx<'_, '_>,
    gap: u16,
    children: &[UiNode],
    path: &str,
) -> AnyElement {
    let rendered = render_children(rctx, children, path, "c");
    v_flex()
        .w_full()
        .min_w_0()
        .gap(px(f32::from(gap)))
        .children(rendered)
        .into_any_element()
}

fn render_row(
    rctx: &mut RenderCtx<'_, '_>,
    gap: u16,
    children: &[UiNode],
    path: &str,
) -> AnyElement {
    let rendered = render_children(rctx, children, path, "r");
    h_flex()
        .flex_wrap()
        .min_w_0()
        .items_center()
        .gap(px(f32::from(gap)))
        .children(rendered)
        .into_any_element()
}

fn render_grid(
    rctx: &mut RenderCtx<'_, '_>,
    columns: u8,
    gap: u16,
    children: &[UiNode],
    path: &str,
) -> AnyElement {
    let rendered: Vec<AnyElement> = render_children(rctx, children, path, "g")
        .into_iter()
        .map(|child| {
            div()
                .flex()
                .flex_col()
                .min_w_0()
                .h_full()
                .overflow_hidden()
                .child(child)
                .into_any_element()
        })
        .collect();
    div()
        .grid()
        .grid_cols(u16::from(columns.max(1)))
        .items_stretch()
        .gap(px(f32::from(gap)))
        .w_full()
        .min_w_0()
        .children(rendered)
        .into_any_element()
}

fn render_card(
    rctx: &mut RenderCtx<'_, '_>,
    title: Option<&str>,
    tone: UiTone,
    children: &[UiNode],
    path: &str,
) -> AnyElement {
    let (bg, border, title_fg) = tone_card_colors(tone, rctx.palette);
    let rendered = render_children(rctx, children, path, "k");
    let mut card = v_flex()
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .gap_2()
        .p_3p5()
        .rounded(px(rctx.palette.radius))
        .bg(bg)
        .border_1()
        .border_color(border);
    if let Some(text) = title.filter(|t| !t.trim().is_empty()) {
        card = card.child(
            div()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(title_fg)
                .child(text.to_owned()),
        );
    }
    let card = card.children(rendered);
    let fade = AnimationSpec {
        kind: AnimationKind::FadeIn,
        duration_ms: 150,
        easing: AnimationEasing::EaseOut,
        repeat: false,
    };
    apply_animation(
        card,
        SharedString::from(format!("anim-card-{path}")),
        Some(&fade),
    )
}

fn apply_node_style<E: gpui::Styled>(mut el: E, style: &NodeStyle, palette: NachoPalette) -> E {
    el = match style.axis {
        Axis::Vertical => el.flex_col(),
        Axis::Horizontal => el.flex_row(),
    };
    if let Some(gap) = style.gap {
        el = el.gap(px(f32::from(gap)));
    }
    if let Some(width) = style.width {
        el = el.w(px(f32::from(width)));
        if style.flex_grow.is_none() {
            el = el.flex_shrink_0();
        }
    }
    if let Some(max_width) = style.max_width {
        if style.width.is_none() && style.center_x {
            el = el.w_full();
        }
        el = el.max_w(px(f32::from(max_width)));
    }
    if let Some(height) = style.height {
        el = el.h(px(f32::from(height)));
        if style.flex_grow.is_none() {
            el = el.flex_shrink_0();
        }
    }
    if let Some(max_pct) = style.max_height_pct {
        el = if max_pct >= 100 {
            el.max_h_full().min_h_0()
        } else {
            el.max_h(relative(f32::from(max_pct) / 100.0)).min_h_0()
        };
    }
    if let Some(px_val) = style.padding_x {
        el = el.px(px(f32::from(px_val)));
    }
    if let Some(py_val) = style.padding_y {
        el = el.py(px(f32::from(py_val)));
    }
    apply_flex_and_box_style(el, style, palette)
}

fn apply_flex_and_box_style<E: gpui::Styled>(
    mut el: E,
    style: &NodeStyle,
    palette: NachoPalette,
) -> E {
    if let Some(grow) = style.flex_grow
        && grow > 0
    {
        el = if grow == 1 {
            el.flex_1()
        } else {
            el.flex_grow(f32::from(grow))
        }
        .min_w_0()
        .min_h_0();
    }
    if let Some(bg) = style.bg.and_then(|kind| surface_bg_color(kind, palette)) {
        el = el.bg(bg);
    }
    if let Some(border) = style.border {
        let color = if style.bg == Some(SurfaceBg::AccentSoft) {
            Hsla {
                a: 0.30,
                ..palette.accent
            }
        } else {
            palette.border
        };
        el = apply_border_side(el, border, color);
    }
    if let Some(radius) = style.radius {
        el = el.rounded(px(f32::from(radius)));
    }
    if let Some(align) = style.align {
        el = apply_align(el, align);
    }
    if let Some(justify) = style.justify {
        el = apply_justify(el, justify);
    }
    if style.center_x {
        el = el.mx_auto();
    }
    if style.full_height {
        el = el.h_full();
    }
    el
}

fn surface_bg_color(kind: SurfaceBg, palette: NachoPalette) -> Option<Hsla> {
    match kind {
        SurfaceBg::Transparent => None,
        SurfaceBg::Canvas => Some(palette.canvas),
        SurfaceBg::Panel => Some(palette.panel),
        SurfaceBg::Card => Some(palette.card),
        SurfaceBg::Hover => Some(palette.hover),
        SurfaceBg::Code => Some(palette.code_bg),
        SurfaceBg::Accent => Some(palette.accent),
        SurfaceBg::AccentSoft => Some(palette.accent_soft),
        SurfaceBg::SuccessSoft => Some(palette.active_bg),
        SurfaceBg::WarningSoft => Some(palette.pending_bg),
        SurfaceBg::DangerSoft => Some(palette.failed_bg),
        SurfaceBg::UserBubble => Some(palette.user_bubble),
    }
}

fn apply_border_side<E: gpui::Styled>(el: E, side: BorderSide, color: Hsla) -> E {
    let styled = el.border_color(color);
    match side {
        BorderSide::All => styled.border_1(),
        BorderSide::Top => styled.border_t_1(),
        BorderSide::Bottom => styled.border_b_1(),
        BorderSide::Left => styled.border_l_1(),
        BorderSide::Right => styled.border_r_1(),
    }
}

fn apply_align<E: gpui::Styled>(el: E, align: Align) -> E {
    match align {
        Align::Start => el.items_start(),
        Align::Center => el.items_center(),
        Align::End => el.items_end(),
        Align::Stretch => el.items_stretch(),
    }
}

fn apply_justify<E: gpui::Styled>(el: E, justify: Justify) -> E {
    match justify {
        Justify::Start => el.justify_start(),
        Justify::Center => el.justify_center(),
        Justify::End => el.justify_end(),
        Justify::Between => el.justify_between(),
    }
}

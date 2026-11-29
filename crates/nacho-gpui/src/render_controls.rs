use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;

use gpui::{
    Anchor, AnyElement, App, Bounds, ExternalPaths, Focusable as _, FontWeight, Hsla,
    InteractiveElement as _, IntoElement, MouseButton, MouseDownEvent, ParentElement as _, Pixels,
    SharedString, StatefulInteractiveElement as _, Styled as _, anchored, deferred, div, img,
    point, prelude::FluentBuilder as _, px,
};
use gpui_component::input::{Input, Textarea};
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::switch::Switch;
use gpui_component::tooltip::Tooltip;
use gpui_component::{FocusableExt as _, Icon, Sizable as _, Size, h_flex, v_flex};
use nacho_contracts::ui::{
    AnimationEasing, AnimationKind, AnimationSpec, ButtonVariant, DropdownItem, DropdownPin,
    DropdownSidePanel, DropdownTriggerStyle, MenuDivider, MenuPlacement, UiActionReq, UiNode,
    UiTone,
};
use serde_json::{Value, json};

use crate::app::{ComposerSpec, NachoApp, TextInputSpec};
use crate::assets::resolve_icon_path;
use crate::render_anim::{apply_animation, apply_collapse_animation};
use crate::theme::NachoPalette;
use crate::ui_renderer::{RenderCtx, render_children, tone_badge_colors, tone_dot_color, tone_fg};

pub fn render_control_node(
    rctx: &mut RenderCtx<'_, '_>,
    node: &UiNode,
    path: &str,
) -> AnyElement {
    match node {
        UiNode::Dropdown { .. } => render_dropdown(rctx, node, path),
        UiNode::Button { .. } => render_button(rctx, node, path),
        UiNode::ActionButton { .. } => render_action_button(rctx, node, path),
        UiNode::ListItem { .. } => render_list_item(rctx, node, path),
        UiNode::ToggleSwitch { .. } => render_toggle_switch(rctx, node, path),
        UiNode::Collapsible { .. } => render_collapsible(rctx, node, path),
        UiNode::TextInput { .. } => render_text_input(rctx, node),
        UiNode::Composer { .. } => render_composer(rctx, node, path),
        UiNode::WindowControls => render_window_controls(rctx),
        _ => div().into_any_element(),
    }
}

fn render_window_controls(rctx: &mut RenderCtx<'_, '_>) -> AnyElement {
    if rctx.app.ui.layout.use_system_titlebar.unwrap_or(false) {
        return div().into_any_element();
    }
    let group = SharedString::from("window-traffic-lights");
    let close = traffic_dot(
        "win-close",
        gpui::rgb(0xFF5F56).into(),
        "×",
        group.clone(),
        rctx.cx.listener(|_, _, window, cx| {
            cx.stop_propagation();
            window.remove_window();
        }),
    );
    let minimize = traffic_dot(
        "win-minimize",
        gpui::rgb(0xFFBD2E).into(),
        "−",
        group.clone(),
        rctx.cx.listener(|_, _, window, cx| {
            cx.stop_propagation();
            window.minimize_window();
        }),
    );
    let zoom = traffic_dot(
        "win-zoom",
        gpui::rgb(0x27C93F).into(),
        "+",
        group.clone(),
        rctx.cx.listener(|_, _, window, cx| {
            cx.stop_propagation();
            window.zoom_window();
        }),
    );
    h_flex()
        .group(group)
        .items_center()
        .gap(px(7.))
        .pr_1()
        .flex_shrink_0()
        .children([close, minimize, zoom])
        .into_any_element()
}

fn traffic_dot(
    id: &'static str,
    color: Hsla,
    glyph: &'static str,
    group: SharedString,
    handler: impl Fn(&gpui::ClickEvent, &mut gpui::Window, &mut App) + 'static,
) -> AnyElement {
    let glyph_color: Hsla = gpui::rgba(0x000000A8).into();
    div()
        .id(id)
        .size(px(12.))
        .rounded(px(99.))
        .bg(color)
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, |_, window, _| {
            window.prevent_default();
        })
        .on_click(handler)
        .child(
            div()
                .text_size(px(9.))
                .line_height(px(9.))
                .font_weight(FontWeight::BOLD)
                .text_color(glyph_color)
                .opacity(0.0)
                .group_hover(group, |s| s.opacity(1.0))
                .child(glyph),
        )
        .into_any_element()
}

struct ButtonStyle {
    bg: Hsla,
    hover_bg: Hsla,
    pressed_bg: Hsla,
    border: Option<Hsla>,
    hover_border: Option<Hsla>,
    fg: Hsla,
    icon_fg: Hsla,
    hover_fg: Hsla,
}

fn button_style(variant: ButtonVariant, palette: NachoPalette) -> ButtonStyle {
    match variant {
        ButtonVariant::Primary | ButtonVariant::CircleSend => ButtonStyle {
            bg: palette.accent,
            hover_bg: palette.accent_hover,
            pressed_bg: palette.accent,
            border: None,
            hover_border: None,
            fg: palette.accent_ink,
            icon_fg: palette.accent_ink,
            hover_fg: palette.accent_ink,
        },
        ButtonVariant::Secondary => ButtonStyle {
            bg: palette.card,
            hover_bg: palette.hover,
            pressed_bg: palette.pressed,
            border: Some(palette.border),
            hover_border: Some(palette.border_strong),
            fg: palette.text,
            icon_fg: palette.muted,
            hover_fg: palette.text,
        },
        ButtonVariant::Ghost | ButtonVariant::Icon => ButtonStyle {
            bg: gpui::transparent_black(),
            hover_bg: palette.hover,
            pressed_bg: palette.pressed,
            border: None,
            hover_border: None,
            fg: palette.muted,
            icon_fg: palette.muted,
            hover_fg: palette.text,
        },
        ButtonVariant::CompactIcon => ButtonStyle {
            bg: gpui::transparent_black(),
            hover_bg: palette.pressed,
            pressed_bg: palette.border_strong,
            border: Some(gpui::transparent_black()),
            hover_border: Some(palette.border_strong),
            fg: palette.muted,
            icon_fg: palette.muted,
            hover_fg: palette.text,
        },
        ButtonVariant::Danger | ButtonVariant::CircleStop => danger_button_style(palette),
    }
}

fn danger_button_style(palette: NachoPalette) -> ButtonStyle {
    ButtonStyle {
        bg: palette.failed_bg,
        hover_bg: Hsla {
            a: 0.26,
            ..palette.failed_fg
        },
        pressed_bg: Hsla {
            a: 0.34,
            ..palette.failed_fg
        },
        border: Some(Hsla {
            a: 0.32,
            ..palette.failed_fg
        }),
        hover_border: Some(Hsla {
            a: 0.55,
            ..palette.failed_fg
        }),
        fg: palette.failed_fg,
        icon_fg: palette.failed_fg,
        hover_fg: palette.failed_fg,
    }
}

fn render_button(rctx: &mut RenderCtx<'_, '_>, node: &UiNode, path: &str) -> AnyElement {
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
        surface_id: String::new(),
        plugin_id: String::new(),
        service: String::new(),
        action_id: action_id.clone(),
        payload: payload.clone(),
    };
    let variant = match tone {
        UiTone::Accent => ButtonVariant::Primary,
        UiTone::Danger => ButtonVariant::Danger,
        UiTone::Muted => ButtonVariant::Ghost,
        UiTone::Default | UiTone::Success | UiTone::Warning => ButtonVariant::Secondary,
    };
    let style = button_style(variant, rctx.palette);
    let hover_border = style.hover_border;
    let mut el = h_flex()
        .id(SharedString::from(format!("ui-btn-{path}-{action_id}")))
        .h(px(28.))
        .px_2p5()
        .rounded(px(8.))
        .items_center()
        .justify_center()
        .bg(style.bg)
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(style.fg)
        .cursor_pointer()
        .hover(move |s| {
            let s = s.bg(style.hover_bg).text_color(style.hover_fg);
            if let Some(border) = hover_border {
                s.border_color(border)
            } else {
                s
            }
        })
        .active(move |s| s.bg(style.pressed_bg))
        .child(label.clone());
    if let Some(border) = style.border {
        el = el.border_1().border_color(border);
    }
    el.on_click(rctx.cx.listener(move |this, _, _, cx| {
        this.dispatch_ui_action(req.clone(), cx);
    }))
    .into_any_element()
}

fn apply_button_interactions(
    el: gpui::Stateful<gpui::Div>,
    style: ButtonStyle,
) -> gpui::Stateful<gpui::Div> {
    el.cursor_pointer()
        .hover(move |s| {
            let s = s.bg(style.hover_bg).text_color(style.hover_fg);
            if let Some(border) = style.hover_border {
                s.border_color(border)
            } else {
                s
            }
        })
        .active(move |s| s.bg(style.pressed_bg))
}

fn render_action_button(rctx: &mut RenderCtx<'_, '_>, node: &UiNode, path: &str) -> AnyElement {
    let UiNode::ActionButton {
        id,
        label,
        icon,
        tooltip,
        variant,
        service,
        plugin_id,
        action_id,
        payload,
        field_ids,
        disabled,
    } = node
    else {
        return div().into_any_element();
    };
    let base_req = UiActionReq {
        surface_id: id.clone(),
        plugin_id: plugin_id.clone(),
        service: service.clone(),
        action_id: action_id.clone(),
        payload: payload.clone(),
    };
    if matches!(*variant, ButtonVariant::CircleSend | ButtonVariant::CircleStop) {
        return render_circle_action(rctx, node, path, base_req, *variant);
    }
    let style = button_style(*variant, rctx.palette);
    let hover_group = SharedString::from(format!("act-grp-{id}-{path}"));
    let mut el = styled_action_shell(
        SharedString::from(format!("act-{id}-{path}")),
        *variant,
        label.is_none(),
        &style,
    )
    .group(hover_group.clone());
    if let Some(icon_name) = icon {
        let px_size = if *variant == ButtonVariant::CompactIcon { 12. } else { 14. };
        el = el.child(action_button_icon(icon_name, px_size, style.icon_fg, style.hover_fg, hover_group));
    }
    if let Some(text) = label {
        el = el.child(div().truncate().child(text.clone()));
    }
    el = apply_action_tooltip(el, tooltip.as_deref());
    if *disabled {
        return el.opacity(0.45).into_any_element();
    }
    bind_action_click(rctx, el, style, base_req, field_ids.clone())
}

fn bind_action_click(
    rctx: &mut RenderCtx<'_, '_>,
    el: gpui::Stateful<gpui::Div>,
    style: ButtonStyle,
    base_req: UiActionReq,
    field_ids: Vec<String>,
) -> AnyElement {
    apply_button_interactions(el, style)
        .on_mouse_down(MouseButton::Left, |_, window, _| {
            window.prevent_default();
        })
        .on_click(rctx.cx.listener(move |this, _, window, cx| {
            cx.stop_propagation();
            let mut req = base_req.clone();
            if !field_ids.is_empty() {
                req.payload = inject_fields(this, &req.payload, &field_ids, cx);
                this.clear_masked_fields(&field_ids, window, cx);
            }
            this.dispatch_ui_action(req, cx);
        }))
        .into_any_element()
}

fn apply_action_tooltip(
    el: gpui::Stateful<gpui::Div>,
    tooltip: Option<&str>,
) -> gpui::Stateful<gpui::Div> {
    match tooltip.filter(|t| !t.trim().is_empty()) {
        Some(tip) => {
            let tip_text = tip.to_owned();
            el.tooltip(move |window, cx| Tooltip::new(tip_text.clone()).build(window, cx))
        }
        None => el,
    }
}

fn hover_icon_path(
    path: impl Into<SharedString>,
    size_px: f32,
    color: Hsla,
    hover_color: Hsla,
    group: SharedString,
) -> AnyElement {
    div()
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .text_color(color)
        .group_hover(group, move |s| s.text_color(hover_color))
        .child(Icon::empty().path(path).size(px(size_px)))
        .into_any_element()
}

fn action_button_icon(
    name: &str,
    size_px: f32,
    color: Hsla,
    hover_color: Hsla,
    group: SharedString,
) -> AnyElement {
    hover_icon_path(resolve_icon_path(name), size_px, color, hover_color, group)
}

fn styled_action_shell(
    id: SharedString,
    variant: ButtonVariant,
    icon_only: bool,
    style: &ButtonStyle,
) -> gpui::Stateful<gpui::Div> {
    let mut el = h_flex()
        .id(id)
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .gap_1p5()
        .bg(style.bg)
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(style.fg);
    el = if variant == ButtonVariant::CompactIcon {
        el.size(px(22.)).rounded(px(6.))
    } else if icon_only {
        el.size(px(28.)).rounded(px(7.))
    } else if matches!(variant, ButtonVariant::Ghost | ButtonVariant::Icon) {
        el.h(px(28.)).px_2().rounded(px(7.))
    } else {
        el.h(px(30.)).px_2p5().rounded(px(8.))
    };
    if let Some(border) = style.border {
        el = el.border_1().border_color(border);
    }
    el
}

fn circle_action_colors(is_stop: bool, disabled: bool, palette: NachoPalette) -> (Hsla, Hsla, Hsla) {
    if disabled {
        return (palette.hover, palette.hover, palette.muted);
    }
    if is_stop {
        let hover = Hsla {
            a: 0.86,
            ..palette.failed_fg
        };
        return (palette.failed_fg, hover, palette.accent_ink);
    }
    (palette.accent, palette.accent_hover, palette.accent_ink)
}

fn render_circle_action(
    rctx: &mut RenderCtx<'_, '_>,
    node: &UiNode,
    path: &str,
    base_req: UiActionReq,
    variant: ButtonVariant,
) -> AnyElement {
    let UiNode::ActionButton {
        id,
        icon,
        tooltip,
        field_ids,
        disabled,
        ..
    } = node
    else {
        return div().into_any_element();
    };
    let is_stop = variant == ButtonVariant::CircleStop;
    let icon_name = icon
        .as_deref()
        .unwrap_or(if is_stop { "square" } else { "arrow-up" });
    let (bg, hover_bg, icon_color) = circle_action_colors(is_stop, *disabled, rctx.palette);
    let mut el = div()
        .id(SharedString::from(format!("send-{id}-{path}")))
        .size(px(30.))
        .rounded(px(99.))
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .bg(bg)
        .child(
            Icon::empty()
                .path(resolve_icon_path(icon_name))
                .size(px(if is_stop { 12. } else { 15. }))
                .text_color(icon_color),
        );
    el = apply_action_tooltip(el, tooltip.as_deref());
    if !*disabled {
        let field_ids = field_ids.clone();
        el = el
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .active(move |s| s.bg(bg).opacity(0.88))
            .on_click(rctx.cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                let mut req = base_req.clone();
                if !field_ids.is_empty() {
                    let images = this.collect_composer_images(&field_ids);
                    req.payload = inject_fields(this, &req.payload, &field_ids, cx);
                    if images.is_empty() || this.composer_allows_images(&field_ids) {
                        this.clear_composer_fields(&field_ids, window, cx);
                    }
                }
                this.dispatch_ui_action(req, cx);
            }));
    }
    el.into_any_element()
}

fn inject_fields(
    app: &NachoApp,
    base_payload: &Value,
    field_ids: &[String],
    cx: &App,
) -> Value {
    let fields = app.collect_field_values(field_ids, cx);
    let images = app.collect_composer_images(field_ids);
    let mut merged = match base_payload {
        Value::Object(map) => map.clone(),
        _ => serde_json::Map::new(),
    };
    merged.insert("fields".to_owned(), Value::Object(fields));
    if !images.is_empty()
        && let Ok(val) = serde_json::to_value(&images)
    {
        merged.insert("images".to_owned(), val);
    }
    Value::Object(merged)
}

fn list_item_shell(
    id: SharedString,
    group_id: SharedString,
    active: bool,
    palette: NachoPalette,
) -> gpui::Stateful<gpui::Div> {
    let hover_bg = if active { palette.hover } else { palette.card };
    let hover_border = if active {
        palette.border_strong
    } else {
        gpui::transparent_black()
    };
    h_flex()
        .id(id)
        .group(group_id)
        .w_full()
        .min_w_0()
        .min_h(px(36.))
        .overflow_hidden()
        .items_center()
        .gap_2()
        .px_2p5()
        .py_1p5()
        .rounded(px(7.))
        .border_1()
        .border_color(if active {
            palette.border_strong
        } else {
            gpui::transparent_black()
        })
        .cursor_pointer()
        .bg(if active {
            palette.hover
        } else {
            gpui::transparent_black()
        })
        .hover(move |s| s.bg(hover_bg).border_color(hover_border))
        .active(move |s| s.bg(palette.pressed))
}

fn render_list_item(rctx: &mut RenderCtx<'_, '_>, node: &UiNode, path: &str) -> AnyElement {
    let UiNode::ListItem {
        id,
        icon,
        title,
        subtitle,
        trailing,
        badge,
        active,
        service,
        plugin_id,
        action_id,
        payload,
    } = node
    else {
        return div().into_any_element();
    };
    let palette = rctx.palette;
    let req = UiActionReq {
        surface_id: id.clone(),
        plugin_id: plugin_id.clone(),
        service: service.clone(),
        action_id: action_id.clone(),
        payload: payload.clone(),
    };
    let group_id = SharedString::from(format!("list-grp-{id}-{path}"));
    let mut row = list_item_shell(
        SharedString::from(format!("list-item-{id}-{path}")),
        group_id.clone(),
        *active,
        palette,
    );
    if let Some(icon_name) = icon {
        let icon_color = if *active { palette.text } else { palette.muted };
        row = row.child(hover_icon_path(
            resolve_icon_path(icon_name),
            14.,
            icon_color,
            palette.text,
            group_id,
        ));
    }
    row = row.child(render_list_item_text(title, subtitle.as_deref(), *active, palette));
    row = append_list_item_right(row, badge.as_deref(), trailing.as_deref(), palette);
    row.on_click(rctx.cx.listener(move |this, _, _, cx| {
        this.dispatch_ui_action(req.clone(), cx);
    }))
    .into_any_element()
}

fn append_list_item_right(
    mut row: gpui::Stateful<gpui::Div>,
    badge: Option<&str>,
    trailing: Option<&str>,
    palette: NachoPalette,
) -> gpui::Stateful<gpui::Div> {
    if let Some(badge_text) = badge.filter(|b| !b.trim().is_empty()) {
        row = row.child(render_list_item_badge(badge_text, palette));
    }
    if let Some(trailing_text) = trailing.filter(|t| !t.trim().is_empty()) {
        row = row.child(render_collapsible_trailing(trailing_text, palette));
    }
    row
}

fn render_list_item_text(
    title: &str,
    subtitle: Option<&str>,
    active: bool,
    palette: NachoPalette,
) -> AnyElement {
    let mut col = v_flex().flex_1().min_w_0().gap_0p5().child(
        div()
            .text_xs()
            .font_weight(if active {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::MEDIUM
            })
            .text_color(palette.text)
            .truncate()
            .child(title.to_owned()),
    );
    if let Some(sub) = subtitle.filter(|s| !s.trim().is_empty()) {
        col = col.child(
            div()
                .text_xs()
                .text_color(palette.muted)
                .truncate()
                .child(sub.to_owned()),
        );
    }
    col.into_any_element()
}

fn render_list_item_badge(label: &str, palette: NachoPalette) -> AnyElement {
    let (fg, bg) = tone_badge_colors(UiTone::Muted, palette);
    div()
        .flex_shrink_0()
        .px(px(6.))
        .py(px(1.))
        .rounded(px(5.))
        .bg(bg)
        .border_1()
        .border_color(palette.border)
        .text_size(px(11.))
        .line_height(px(14.))
        .text_color(fg)
        .child(label.to_owned())
        .into_any_element()
}

fn render_toggle_switch(rctx: &mut RenderCtx<'_, '_>, node: &UiNode, path: &str) -> AnyElement {
    let UiNode::ToggleSwitch {
        id,
        label,
        checked,
        service,
        plugin_id,
        action_id,
        payload,
    } = node
    else {
        return div().into_any_element();
    };
    let req = UiActionReq {
        surface_id: id.clone(),
        plugin_id: plugin_id.clone(),
        service: service.clone(),
        action_id: action_id.clone(),
        payload: payload.clone(),
    };
    let app_entity = rctx.cx.entity().clone();
    let mut switch = Switch::new(SharedString::from(format!("switch-{id}-{path}")))
        .checked(*checked)
        .with_size(Size::Small);
    if let Some(text) = label {
        switch = switch.label(text.clone());
    } else {
        switch = switch.accessibility_label(id.clone());
    }
    switch
        .on_change(move |next, _, cx| {
            let mut next_req = req.clone();
            next_req.payload = match &next_req.payload {
                Value::Object(map) => {
                    let mut merged = map.clone();
                    merged.insert("checked".to_owned(), Value::Bool(*next));
                    Value::Object(merged)
                }
                _ => json!({ "checked": *next }),
            };
            app_entity.update(cx, |this, cx| {
                this.dispatch_ui_action(next_req, cx);
            });
        })
        .into_any_element()
}

fn render_collapsible(rctx: &mut RenderCtx<'_, '_>, node: &UiNode, path: &str) -> AnyElement {
    let UiNode::Collapsible {
        id,
        default_open,
        children,
        ..
    } = node
    else {
        return div().into_any_element();
    };
    let palette = rctx.palette;
    let open = rctx.app.is_disclosure_open(id, *default_open);
    let collapsing = !open && rctx.app.is_disclosure_collapsing(id);
    let epoch = rctx.app.disclosure_epoch(id);
    let header = render_collapsible_header(rctx, node, path, open);
    let mut container = v_flex().w_full().gap_1().child(header);
    if (open || collapsing) && !children.is_empty() {
        let rendered = render_children(rctx, children, path, "d");
        let body = v_flex()
            .gap_1p5()
            .pl_4()
            .pt_1()
            .border_l_1()
            .border_color(palette.border)
            .children(rendered);
        let animated = if collapsing {
            apply_collapse_animation(body, SharedString::from(format!("coll-close-{id}-{epoch}")), 140)
        } else {
            let expand_spec = AnimationSpec {
                kind: AnimationKind::SlideDown,
                duration_ms: 175,
                easing: AnimationEasing::EaseOut,
                repeat: false,
            };
            apply_animation(
                body,
                SharedString::from(format!("coll-open-{id}-{epoch}")),
                Some(&expand_spec),
            )
        };
        container = container.child(animated);
    }
    container.into_any_element()
}

fn render_collapsible_header(
    rctx: &mut RenderCtx<'_, '_>,
    node: &UiNode,
    path: &str,
    open: bool,
) -> AnyElement {
    let UiNode::Collapsible {
        id,
        trailing,
        default_open,
        ..
    } = node
    else {
        return div().into_any_element();
    };
    let palette = rctx.palette;
    let group_id = SharedString::from(format!("coll-grp-{id}-{path}"));
    let left = render_collapsible_left(node, open, palette, group_id.clone());
    let toggle_id = id.clone();
    let default_val = *default_open;
    let mut header = h_flex()
        .id(SharedString::from(format!("coll-{id}-{path}")))
        .group(group_id)
        .w_full()
        .items_center()
        .justify_between()
        .gap_2()
        .px_2()
        .py_0p5()
        .rounded(px(6.))
        .cursor_pointer()
        .hover(move |s| s.bg(palette.hover))
        .active(move |s| s.bg(palette.pressed))
        .child(left)
        .on_click(rctx.cx.listener(move |this, _, _, cx| {
            this.toggle_disclosure(&toggle_id, default_val, cx);
        }));
    if let Some(meta) = trailing.as_deref().filter(|t| !t.trim().is_empty()) {
        header = header.child(render_collapsible_trailing(meta, palette));
    }
    header.into_any_element()
}

fn render_collapsible_trailing(meta: &str, palette: NachoPalette) -> AnyElement {
    if meta == "ok" {
        return Icon::empty()
            .path("icons/check.svg")
            .size(px(13.))
            .text_color(palette.active_fg)
            .flex_shrink_0()
            .into_any_element();
    }
    if meta == "failed" {
        return Icon::empty()
            .path("icons/x.svg")
            .size(px(13.))
            .text_color(palette.failed_fg)
            .flex_shrink_0()
            .into_any_element();
    }
    if let Some((add, del)) = parse_diff_trailing(meta) {
        return h_flex()
            .items_center()
            .gap_1p5()
            .flex_shrink_0()
            .text_xs()
            .font_family("monospace")
            .child(div().text_color(palette.active_fg).child(add.to_owned()))
            .child(div().text_color(palette.failed_fg).child(del.to_owned()))
            .into_any_element();
    }
    div()
        .text_xs()
        .font_family("monospace")
        .text_color(palette.muted)
        .flex_shrink_0()
        .child(meta.to_owned())
        .into_any_element()
}

fn parse_diff_trailing(meta: &str) -> Option<(&str, &str)> {
    let mut parts = meta.split_whitespace();
    let add = parts.next()?;
    let del = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let add_digits = add.strip_prefix('+')?;
    let del_digits = del.strip_prefix('-')?;
    if add_digits.is_empty()
        || del_digits.is_empty()
        || !add_digits.bytes().all(|b| b.is_ascii_digit())
        || !del_digits.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    Some((add, del))
}

fn render_collapsible_left(
    node: &UiNode,
    open: bool,
    palette: NachoPalette,
    group_id: SharedString,
) -> AnyElement {
    let UiNode::Collapsible {
        title,
        subtitle,
        icon,
        tone,
        ..
    } = node
    else {
        return div().into_any_element();
    };
    let chevron = if open {
        "chevron-down"
    } else {
        "chevron-right"
    };
    let mut left = h_flex().items_center().gap_2().min_w_0().child(hover_icon_path(
        format!("icons/{chevron}.svg"),
        14.,
        palette.muted,
        palette.text,
        group_id.clone(),
    ));
    if let Some(icon_name) = icon {
        let base_color = if *tone == UiTone::Default {
            palette.muted
        } else {
            tone_fg(*tone, palette)
        };
        let hover_color = if *tone == UiTone::Default {
            palette.text
        } else {
            base_color
        };
        left = left.child(hover_icon_path(
            resolve_icon_path(icon_name),
            14.,
            base_color,
            hover_color,
            group_id,
        ));
    }
    left = left.child(
        div()
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .text_color(tone_fg(*tone, palette))
            .truncate()
            .child(title.clone()),
    );
    if let Some(sub) = subtitle.as_deref().filter(|s| !s.trim().is_empty()) {
        left = left.child(
            div()
                .text_xs()
                .text_color(palette.muted)
                .truncate()
                .child(sub.to_owned()),
        );
    }
    left.into_any_element()
}

const DROPDOWN_SEARCH_THRESHOLD: usize = 8;
const DROPDOWN_VISIBLE_LIMIT: usize = 100;

fn render_dropdown(rctx: &mut RenderCtx<'_, '_>, node: &UiNode, path: &str) -> AnyElement {
    let UiNode::Dropdown {
        id,
        label,
        items,
        placement,
        trigger_style,
        ..
    } = node
    else {
        return div().into_any_element();
    };
    let full_width_profile =
        matches!(trigger_style, DropdownTriggerStyle::Profile) && !label.trim().is_empty();
    let searchable = items.len() > DROPDOWN_SEARCH_THRESHOLD;
    let is_open = rctx.app.open_dropdown.as_deref() == Some(id.as_str());
    let trigger_bounds = Rc::new(Cell::new(Bounds::default()));
    let bounds_capture = Rc::clone(&trigger_bounds);
    let trigger = render_dropdown_trigger(rctx, node, path, is_open, searchable);
    let trigger_wrap = div()
        .when(full_width_profile, |el| el.w_full())
        .on_children_prepainted(move |bounds, _, _| {
            if let Some(first) = bounds.first() {
                bounds_capture.set(*first);
            }
        })
        .child(trigger);

    let opens_up = matches!(placement, MenuPlacement::Top);
    let popup = is_open.then(|| {
        let menu = render_dropdown_menu(rctx, node, path, trigger_bounds, searchable);
        render_dropdown_anchor(menu, opens_up)
    });
    let mut container = v_flex()
        .relative()
        .when(full_width_profile, |el| el.w_full());
    if opens_up && let Some(el) = popup {
        container = container.child(el).child(trigger_wrap);
    } else if let Some(el) = popup {
        container = container.child(trigger_wrap).child(el);
    } else {
        container = container.child(trigger_wrap);
    }
    container.into_any_element()
}

fn render_dropdown_anchor(menu: AnyElement, opens_up: bool) -> AnyElement {
    let anchor = if opens_up {
        Anchor::BottomLeft
    } else {
        Anchor::TopLeft
    };
    let dy = if opens_up { px(-6.) } else { px(6.) };
    div()
        .h(px(0.))
        .child(
            deferred(
                anchored()
                    .anchor(anchor)
                    .offset(point(px(0.), dy))
                    .snap_to_window_with_margin(px(10.))
                    .child(menu),
            )
            .with_priority(10),
        )
        .into_any_element()
}

fn render_dropdown_trigger(
    rctx: &mut RenderCtx<'_, '_>,
    node: &UiNode,
    path: &str,
    is_open: bool,
    searchable: bool,
) -> AnyElement {
    let UiNode::Dropdown {
        id,
        label,
        subtitle,
        icon,
        avatar,
        status_tone,
        variant,
        trigger_style,
        ..
    } = node
    else {
        return div().into_any_element();
    };
    if matches!(trigger_style, DropdownTriggerStyle::Profile) {
        return render_profile_trigger(
            rctx,
            ProfileTriggerData {
                id,
                path,
                label,
                subtitle: subtitle.as_deref(),
                avatar: avatar.as_deref(),
                status_tone: *status_tone,
                is_open,
                searchable,
            },
        );
    }
    let palette = rctx.palette;
    let is_secondary = matches!(variant, ButtonVariant::Secondary);
    let group_id = SharedString::from(format!("dd-trig-grp-{id}-{path}"));
    let trigger = style_dropdown_trigger(
        h_flex()
            .id(SharedString::from(format!("dd-trigger-{id}-{path}")))
            .group(group_id.clone()),
        is_secondary,
        is_open,
        palette,
    );
    let left = render_dropdown_trigger_left(
        label,
        icon.as_deref(),
        is_secondary,
        palette,
        group_id.clone(),
    );
    let chevron = hover_icon_path("icons/chevron-down.svg", 12., palette.muted, palette.text, group_id);
    let dropdown_id = id.clone();
    trigger
        .child(left)
        .child(chevron)
        .on_mouse_down(MouseButton::Left, |_, window, _| {
            window.prevent_default();
        })
        .on_click(rctx.cx.listener(move |this, _, window, cx| {
            this.toggle_dropdown(dropdown_id.clone(), searchable, window, cx);
        }))
        .into_any_element()
}

struct ProfileTriggerData<'a> {
    id: &'a str,
    path: &'a str,
    label: &'a str,
    subtitle: Option<&'a str>,
    avatar: Option<&'a str>,
    status_tone: Option<UiTone>,
    is_open: bool,
    searchable: bool,
}

fn profile_trigger_shell(
    id: SharedString,
    group_id: SharedString,
    is_open: bool,
    palette: NachoPalette,
) -> gpui::Stateful<gpui::Div> {
    let hover_border = if is_open {
        palette.border_strong
    } else {
        palette.border
    };
    h_flex()
        .id(id)
        .group(group_id)
        .w_full()
        .min_w_0()
        .items_center()
        .gap_2p5()
        .px_2()
        .py_1p5()
        .rounded(px(9.))
        .border_1()
        .border_color(if is_open {
            palette.border_strong
        } else {
            gpui::transparent_black()
        })
        .cursor_pointer()
        .bg(if is_open {
            palette.hover
        } else {
            gpui::transparent_black()
        })
        .hover(move |s| s.bg(palette.hover).border_color(hover_border))
        .active(move |s| s.bg(palette.pressed))
}

fn render_profile_trigger(rctx: &mut RenderCtx<'_, '_>, data: ProfileTriggerData<'_>) -> AnyElement {
    let palette = rctx.palette;
    let dropdown_id = data.id.to_owned();
    let searchable = data.searchable;
    let avatar = render_profile_avatar(rctx, data.avatar.is_some(), data.status_tone);
    let elem_id = SharedString::from(format!("dd-profile-{}-{}", data.id, data.path));
    if data.label.trim().is_empty() {
        return h_flex()
            .id(elem_id)
            .size(px(34.))
            .rounded(px(9.))
            .items_center()
            .justify_center()
            .cursor_pointer()
            .bg(if data.is_open {
                palette.hover
            } else {
                gpui::transparent_black()
            })
            .hover(move |s| s.bg(palette.hover))
            .active(move |s| s.bg(palette.pressed))
            .child(avatar)
            .on_click(rctx.cx.listener(move |this, _, window, cx| {
                this.toggle_dropdown(dropdown_id.clone(), searchable, window, cx);
            }))
            .into_any_element();
    }
    let group_id = SharedString::from(format!("dd-prof-grp-{}-{}", data.id, data.path));
    let text = render_profile_text(data.label, data.subtitle, data.status_tone, palette);
    let chevrons =
        hover_icon_path("icons/chevrons-up-down.svg", 13., palette.muted, palette.text, group_id.clone());
    profile_trigger_shell(elem_id, group_id, data.is_open, palette)
        .child(avatar)
        .child(text)
        .child(chevrons)
        .on_click(rctx.cx.listener(move |this, _, window, cx| {
            this.toggle_dropdown(dropdown_id.clone(), searchable, window, cx);
        }))
        .into_any_element()
}

fn render_profile_avatar(
    rctx: &RenderCtx<'_, '_>,
    has_avatar: bool,
    _status_tone: Option<UiTone>,
) -> AnyElement {
    let palette = rctx.palette;
    let inner = if has_avatar {
        img(rctx.app.logo_image.clone())
            .size(px(22.))
            .rounded(px(5.))
            .into_any_element()
    } else {
        Icon::empty()
            .path("icons/user.svg")
            .size(px(14.))
            .text_color(palette.text)
            .into_any_element()
    };
    div()
        .size(px(28.))
        .rounded(px(7.))
        .bg(palette.card)
        .border_1()
        .border_color(palette.border)
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .child(inner)
        .into_any_element()
}

fn render_profile_text(
    label: &str,
    subtitle: Option<&str>,
    status_tone: Option<UiTone>,
    palette: NachoPalette,
) -> AnyElement {
    let mut col = v_flex().flex_1().min_w_0().gap_0p5().child(
        div()
            .text_size(px(12.))
            .line_height(px(15.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(palette.text)
            .truncate()
            .child(label.to_owned()),
    );
    if let Some(sub) = subtitle.filter(|s| !s.trim().is_empty()) {
        let mut sub_row = h_flex().items_center().gap_1p5().min_w_0();
        if let Some(tone) = status_tone {
            sub_row = sub_row.child(
                div()
                    .size(px(5.))
                    .rounded(px(99.))
                    .flex_shrink_0()
                    .bg(tone_dot_color(tone, palette)),
            );
        }
        sub_row = sub_row.child(
            div()
                .text_size(px(11.))
                .line_height(px(14.))
                .text_color(palette.muted)
                .truncate()
                .child(sub.to_owned()),
        );
        col = col.child(sub_row);
    }
    col.into_any_element()
}

fn style_dropdown_trigger(
    base: gpui::Stateful<gpui::Div>,
    is_secondary: bool,
    is_open: bool,
    palette: NachoPalette,
) -> gpui::Stateful<gpui::Div> {
    let trigger = base
        .min_w_0()
        .max_w_full()
        .overflow_hidden()
        .items_center()
        .justify_between()
        .gap_2()
        .rounded(px(8.))
        .cursor_pointer()
        .active(move |s| s.bg(palette.pressed));
    if is_secondary {
        trigger
            .w_full()
            .px_3()
            .py_2()
            .bg(if is_open { palette.hover } else { palette.card })
            .border_1()
            .border_color(if is_open { palette.accent } else { palette.border })
            .hover(move |s| {
                s.bg(palette.hover).border_color(if is_open {
                    palette.accent
                } else {
                    palette.border_strong
                })
            })
    } else {
        trigger
            .max_w(px(260.))
            .px_2()
            .py_1()
            .bg(if is_open {
                palette.hover
            } else {
                gpui::transparent_black()
            })
            .hover(move |s| s.bg(palette.hover))
    }
}

fn render_dropdown_trigger_left(
    label: &str,
    icon: Option<&str>,
    is_secondary: bool,
    palette: NachoPalette,
    group_id: SharedString,
) -> AnyElement {
    let mut left = h_flex().items_center().gap_1p5().min_w_0();
    if let Some(icon_name) = icon {
        let base_color = if is_secondary {
            palette.accent
        } else {
            palette.muted
        };
        let hover_color = if is_secondary {
            palette.accent
        } else {
            palette.text
        };
        left = left.child(hover_icon_path(
            resolve_icon_path(icon_name),
            13.,
            base_color,
            hover_color,
            group_id,
        ));
    }
    left.child(
        div()
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .text_color(palette.text)
            .truncate()
            .child(label.to_owned()),
    )
    .into_any_element()
}

struct DropdownMenuSpec<'a> {
    id: &'a str,
    path: &'a str,
    items: &'a [DropdownItem],
    side_panel: Option<&'a DropdownSidePanel>,
    searchable: bool,
}

fn render_dropdown_menu(
    rctx: &mut RenderCtx<'_, '_>,
    node: &UiNode,
    path: &str,
    trigger_bounds: Rc<Cell<Bounds<Pixels>>>,
    searchable: bool,
) -> AnyElement {
    let UiNode::Dropdown {
        id,
        variant,
        menu_animation,
        items,
        side_panel,
        ..
    } = node
    else {
        return div().into_any_element();
    };
    let palette = rctx.palette;
    let has_side = side_panel.as_ref().is_some_and(|panel| !panel.items.is_empty());
    let (content, has_rail) = render_dropdown_menu_body(
        rctx,
        DropdownMenuSpec {
            id,
            path,
            items,
            side_panel: side_panel.as_ref().filter(|panel| !panel.items.is_empty()),
            searchable,
        },
    );
    let menu = apply_dropdown_menu_width(
        v_flex()
            .id(SharedString::from(format!("dd-menu-{id}-{path}")))
            .occlude()
            .rounded(px(12.))
            .bg(palette.panel)
            .border_1()
            .border_color(palette.border)
            .shadow_lg()
            .overflow_hidden()
            .on_mouse_down_out(rctx.cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                if !trigger_bounds.get().contains(&ev.position) {
                    this.close_dropdown(cx);
                }
            }))
            .child(content),
        dropdown_menu_width(*variant, searchable, has_rail, has_side),
    );
    apply_animation(
        menu,
        SharedString::from(format!("anim-dd-{id}-{path}")),
        menu_animation.as_ref(),
    )
}

fn render_dropdown_menu_body(
    rctx: &mut RenderCtx<'_, '_>,
    spec: DropdownMenuSpec<'_>,
) -> (AnyElement, bool) {
    let groups = collect_dropdown_groups(spec.items);
    let has_rail = spec.searchable && !groups.is_empty();
    let (body_items, footer_items) = split_footer_items(spec.items, has_rail);
    let has_pinnable = body_items.iter().any(|item| item.pin.is_some());
    let selected_group =
        resolve_dropdown_group(rctx.app, spec.id, &groups, &body_items, has_pinnable);
    let query = rctx.app.dropdown_query(spec.id, rctx.cx);
    let filtered =
        filter_dropdown_items(&body_items, &query, selected_group.as_deref(), has_pinnable);
    let empty_hint = if query.is_empty() && has_pinnable && selected_group.is_none() {
        "Click the star on any item to pin it here."
    } else {
        "No matches found"
    };
    let main_col = render_dropdown_main_col(
        rctx,
        DropdownMainCol {
            id: spec.id,
            path: spec.path,
            filtered: &filtered,
            footer_items: &footer_items,
            empty_hint,
        },
    );
    if !has_rail && spec.side_panel.is_none() {
        return (main_col, false);
    }
    let mut split = h_flex().w_full().items_stretch();
    if has_rail {
        split = split.child(render_dropdown_group_rail(
            rctx,
            DropdownRailData {
                id: spec.id,
                path: spec.path,
                groups: &groups,
                selected: selected_group.as_deref(),
                has_pinnable,
            },
        ));
    }
    split = split.child(main_col);
    if let Some(panel) = spec.side_panel {
        split = split.child(render_dropdown_side_panel(rctx, panel, spec.path));
    }
    (split.into_any_element(), has_rail)
}

fn render_dropdown_side_panel(
    rctx: &mut RenderCtx<'_, '_>,
    panel: &DropdownSidePanel,
    path: &str,
) -> AnyElement {
    let palette = rctx.palette;
    let mut header = h_flex()
        .w_full()
        .h(px(37.))
        .items_center()
        .justify_between()
        .gap_2()
        .px_3()
        .border_b_1()
        .border_color(palette.border)
        .bg(palette.panel)
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette.muted)
                .flex_shrink_0()
                .child(panel.title.clone()),
        );
    if let Some(subtitle) = panel.subtitle.as_deref().filter(|s| !s.is_empty()) {
        header = header.child(
            div()
                .flex_1()
                .min_w_0()
                .text_right()
                .text_xs()
                .text_color(palette.muted)
                .truncate()
                .child(subtitle.to_owned()),
        );
    }
    let rows: Vec<AnyElement> = panel
        .items
        .iter()
        .enumerate()
        .map(|(idx, item)| render_side_panel_item(rctx, item, path, idx))
        .collect();
    v_flex()
        .w(px(196.))
        .flex_shrink_0()
        .border_l_1()
        .border_color(palette.border)
        .child(header)
        .child(v_flex().w_full().p_1p5().gap_0p5().children(rows))
        .into_any_element()
}

fn render_side_panel_item(
    rctx: &mut RenderCtx<'_, '_>,
    item: &DropdownItem,
    path: &str,
    idx: usize,
) -> AnyElement {
    let palette = rctx.palette;
    let (_, _, hover_bg, pressed_bg) = dropdown_item_colors(item, palette);
    let mut row = h_flex()
        .id(SharedString::from(format!("dd-side-{}-{path}-{idx}", item.id)))
        .w_full()
        .min_w_0()
        .items_center()
        .justify_between()
        .gap_2()
        .px_2p5()
        .py(px(7.))
        .rounded(px(7.))
        .bg(if item.active {
            palette.hover
        } else {
            gpui::transparent_black()
        })
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(13.))
                .font_weight(if item.active {
                    FontWeight::MEDIUM
                } else {
                    FontWeight::NORMAL
                })
                .text_color(palette.text)
                .truncate()
                .child(item.label.clone()),
        );
    if item.active {
        row = row.child(
            Icon::empty()
                .path("icons/check.svg")
                .size(px(13.))
                .text_color(palette.accent)
                .flex_shrink_0(),
        );
    }
    if item.disabled {
        return row.opacity(0.45).into_any_element();
    }
    let req = dropdown_item_req(item);
    row.cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .active(move |s| s.bg(pressed_bg))
        .on_click(rctx.cx.listener(move |this, _, _, cx| {
            this.dispatch_ui_action(req.clone(), cx);
        }))
        .into_any_element()
}

fn resolve_dropdown_group(
    app: &NachoApp,
    id: &str,
    groups: &[(String, Option<String>)],
    body_items: &[&DropdownItem],
    has_pinnable: bool,
) -> Option<String> {
    if let Some(choice) = app.dropdown_group_choice(id) {
        return match choice {
            None => None,
            Some(name) if groups.iter().any(|(group, _)| group == name) => Some(name.to_owned()),
            Some(_) => default_dropdown_group(groups, body_items, has_pinnable),
        };
    }
    default_dropdown_group(groups, body_items, has_pinnable)
}

fn default_dropdown_group(
    groups: &[(String, Option<String>)],
    body_items: &[&DropdownItem],
    has_pinnable: bool,
) -> Option<String> {
    if !has_pinnable {
        return None;
    }
    if body_items
        .iter()
        .any(|item| item.pin.as_ref().is_some_and(|pin| pin.pinned))
    {
        return None;
    }
    body_items
        .iter()
        .find(|item| item.active)
        .and_then(|item| item.group.clone())
        .filter(|name| groups.iter().any(|(group, _)| group == name))
        .or_else(|| groups.first().map(|(group, _)| group.clone()))
}

struct DropdownMainCol<'a> {
    id: &'a str,
    path: &'a str,
    filtered: &'a [&'a DropdownItem],
    footer_items: &'a [&'a DropdownItem],
    empty_hint: &'a str,
}

fn render_dropdown_main_col(
    rctx: &mut RenderCtx<'_, '_>,
    data: DropdownMainCol<'_>,
) -> AnyElement {
    let mut main_col = v_flex().flex_1().min_w_0();
    if let Some(search_entity) = rctx.app.dropdown_search_entity(data.id) {
        main_col = main_col.child(render_dropdown_search(
            search_entity,
            data.filtered.len(),
            rctx.palette,
        ));
    }
    main_col = main_col.child(render_dropdown_list(
        rctx,
        data.id,
        data.path,
        data.filtered,
        data.empty_hint,
    ));
    if !data.footer_items.is_empty() {
        main_col = main_col.child(render_dropdown_footer(rctx, data.footer_items, data.path));
    }
    main_col.into_any_element()
}

fn dropdown_menu_width(
    variant: ButtonVariant,
    searchable: bool,
    has_rail: bool,
    has_side: bool,
) -> Option<f32> {
    let extra = if has_side { 196. } else { 0. };
    if has_rail {
        Some(
            if matches!(variant, ButtonVariant::Secondary) {
                460.
            } else {
                400.
            } + extra,
        )
    } else if searchable {
        Some(
            if matches!(variant, ButtonVariant::Secondary) {
                440.
            } else {
                360.
            } + extra,
        )
    } else if has_side {
        Some(280. + extra)
    } else {
        None
    }
}

fn apply_dropdown_menu_width(
    menu: gpui::Stateful<gpui::Div>,
    fixed_width: Option<f32>,
) -> gpui::Stateful<gpui::Div> {
    match fixed_width {
        Some(width) => menu.w(px(width)),
        None => menu.min_w(px(232.)).max_w(px(300.)),
    }
}

fn collect_dropdown_groups(items: &[DropdownItem]) -> Vec<(String, Option<String>)> {
    let mut groups: Vec<(String, Option<String>)> = Vec::new();
    for item in items {
        let Some(name) = item.group.as_deref().filter(|g| !g.trim().is_empty()) else {
            continue;
        };
        if !groups.iter().any(|(known, _)| known == name) {
            groups.push((name.to_owned(), item.group_icon.clone()));
        }
    }
    groups
}

fn split_footer_items(
    items: &[DropdownItem],
    has_rail: bool,
) -> (Vec<&DropdownItem>, Vec<&DropdownItem>) {
    if !has_rail {
        return (items.iter().collect(), Vec::new());
    }
    let mut body = Vec::with_capacity(items.len());
    let mut footer = Vec::new();
    for item in items {
        if item.group.is_none() && item.divider == MenuDivider::Before {
            footer.push(item);
        } else {
            body.push(item);
        }
    }
    (body, footer)
}

struct DropdownRailData<'a> {
    id: &'a str,
    path: &'a str,
    groups: &'a [(String, Option<String>)],
    selected: Option<&'a str>,
    has_pinnable: bool,
}

fn render_dropdown_group_rail(
    rctx: &mut RenderCtx<'_, '_>,
    data: DropdownRailData<'_>,
) -> AnyElement {
    let palette = rctx.palette;
    let star_tip = if data.has_pinnable { "Pinned" } else { "All" };
    let mut buttons = vec![render_rail_tab(
        rctx,
        RailTabData {
            dropdown_id: data.id,
            tab_key: &format!("rail-all-{}-{}", data.id, data.path),
            group: None,
            tooltip: star_tip,
            icon: "star",
            active: data.selected.is_none(),
        },
    )];
    for (idx, (group, icon)) in data.groups.iter().enumerate() {
        buttons.push(render_rail_tab(
            rctx,
            RailTabData {
                dropdown_id: data.id,
                tab_key: &format!("rail-g{idx}-{}-{}", data.id, data.path),
                group: Some(group.as_str()),
                tooltip: group.as_str(),
                icon: icon.as_deref().unwrap_or("sparkles"),
                active: data.selected == Some(group.as_str()),
            },
        ));
    }
    v_flex()
        .w(px(44.))
        .flex_shrink_0()
        .items_center()
        .py_1p5()
        .gap_1()
        .bg(palette.code_bg)
        .border_r_1()
        .border_color(palette.border)
        .children(buttons)
        .into_any_element()
}

struct RailTabData<'a> {
    dropdown_id: &'a str,
    tab_key: &'a str,
    group: Option<&'a str>,
    tooltip: &'a str,
    icon: &'a str,
    active: bool,
}

fn render_rail_tab(rctx: &mut RenderCtx<'_, '_>, data: RailTabData<'_>) -> AnyElement {
    let palette = rctx.palette;
    let dd_id = data.dropdown_id.to_owned();
    let group_val = data.group.map(str::to_owned);
    let tip_text = data.tooltip.to_owned();
    let group_id = SharedString::from(format!("rail-grp-{}", data.tab_key));
    let icon_color = if data.active {
        palette.text
    } else {
        palette.muted
    };
    let mut btn = h_flex()
        .id(SharedString::from(data.tab_key.to_owned()))
        .group(group_id.clone())
        .relative()
        .size(px(32.))
        .rounded(px(7.))
        .items_center()
        .justify_center()
        .cursor_pointer()
        .bg(if data.active {
            palette.hover
        } else {
            gpui::transparent_black()
        })
        .hover(move |s| s.bg(palette.hover))
        .active(move |s| s.bg(palette.pressed))
        .tooltip(move |window, cx| Tooltip::new(tip_text.clone()).build(window, cx))
        .child(hover_icon_path(
            resolve_icon_path(data.icon),
            15.,
            icon_color,
            palette.text,
            group_id,
        ));
    if data.active {
        btn = btn.child(
            div()
                .absolute()
                .right(px(-5.))
                .w(px(2.))
                .h(px(16.))
                .rounded(px(2.))
                .bg(palette.accent),
        );
    }
    btn.on_click(rctx.cx.listener(move |this, _, _, cx| {
        this.set_dropdown_group(dd_id.clone(), group_val.clone(), cx);
    }))
    .into_any_element()
}

fn render_dropdown_footer(
    rctx: &mut RenderCtx<'_, '_>,
    items: &[&DropdownItem],
    path: &str,
) -> AnyElement {
    let rows: Vec<AnyElement> = items
        .iter()
        .enumerate()
        .map(|(idx, item)| render_dropdown_item(rctx, item, path, 900 + idx))
        .collect();
    v_flex()
        .w_full()
        .p_1p5()
        .border_t_1()
        .border_color(rctx.palette.border)
        .children(rows)
        .into_any_element()
}

fn render_dropdown_search(
    state: gpui::Entity<gpui_component::input::InputState>,
    matched: usize,
    palette: NachoPalette,
) -> AnyElement {
    h_flex()
        .w_full()
        .h(px(37.))
        .items_center()
        .gap_2()
        .px_2p5()
        .border_b_1()
        .border_color(palette.border)
        .bg(palette.panel)
        .child(
            Icon::empty()
                .path("icons/search.svg")
                .size(px(13.))
                .text_color(palette.muted)
                .flex_shrink_0(),
        )
        .child(
            div().flex_1().min_w_0().child(
                Input::new(&state)
                    .appearance(false)
                    .bordered(false)
                    .focus_ring(false)
                    .with_size(Size::Small),
            ),
        )
        .child(
            div()
                .text_xs()
                .font_family("monospace")
                .text_color(palette.muted)
                .flex_shrink_0()
                .child(matched.to_string()),
        )
        .into_any_element()
}

fn render_dropdown_list(
    rctx: &mut RenderCtx<'_, '_>,
    id: &str,
    path: &str,
    filtered: &[&DropdownItem],
    empty_hint: &str,
) -> AnyElement {
    let palette = rctx.palette;
    if filtered.is_empty() {
        return div()
            .px_3()
            .py_4()
            .text_xs()
            .text_color(palette.muted)
            .child(empty_hint.to_owned())
            .into_any_element();
    }
    let mut rows = build_dropdown_rows(rctx, path, filtered);
    if filtered.len() > DROPDOWN_VISIBLE_LIMIT {
        let remaining = filtered.len() - DROPDOWN_VISIBLE_LIMIT;
        rows.push(
            div()
                .px_2p5()
                .py_1p5()
                .text_xs()
                .text_color(palette.muted)
                .child(format!("Type to filter {remaining} more..."))
                .into_any_element(),
        );
    }
    if filtered.len() <= DROPDOWN_SEARCH_THRESHOLD {
        return v_flex()
            .w_full()
            .p_1p5()
            .gap_0p5()
            .children(rows)
            .into_any_element();
    }
    div()
        .w_full()
        .h(px(300.))
        .child(
            v_flex()
                .w_full()
                .p_1p5()
                .gap_0p5()
                .overflow_y_scrollbar()
                .id(SharedString::from(format!("dd-scroll-{id}-{path}")))
                .children(rows),
        )
        .into_any_element()
}

fn build_dropdown_rows(
    rctx: &mut RenderCtx<'_, '_>,
    path: &str,
    filtered: &[&DropdownItem],
) -> Vec<AnyElement> {
    let palette = rctx.palette;
    let mut rows = Vec::with_capacity(filtered.len().min(DROPDOWN_VISIBLE_LIMIT) + 4);
    let mut current_group: Option<&str> = None;
    for (idx, item) in filtered.iter().take(DROPDOWN_VISIBLE_LIMIT).enumerate() {
        let has_divider = item.divider == MenuDivider::Before;
        if has_divider && !rows.is_empty() {
            rows.push(dropdown_divider(palette));
        }
        let next_group = item.group.as_deref().filter(|g| !g.trim().is_empty());
        if next_group != current_group {
            if next_group.is_some() && !rows.is_empty() && !has_divider {
                rows.push(dropdown_divider(palette));
            }
            if let Some(group) = next_group {
                rows.push(render_dropdown_group_header(
                    group,
                    item.group_icon.as_deref(),
                    palette,
                ));
            }
            current_group = next_group;
        }
        rows.push(render_dropdown_item(rctx, item, path, idx));
    }
    rows
}

fn dropdown_divider(palette: NachoPalette) -> AnyElement {
    div()
        .w_full()
        .my_1()
        .h(px(1.))
        .bg(palette.border)
        .into_any_element()
}

fn render_dropdown_group_header(
    label: &str,
    icon: Option<&str>,
    palette: NachoPalette,
) -> AnyElement {
    let mut row = h_flex()
        .w_full()
        .items_center()
        .gap_1p5()
        .px_2p5()
        .pt_1p5()
        .pb_1();
    if let Some(icon_name) = icon {
        row = row.child(
            Icon::empty()
                .path(resolve_icon_path(icon_name))
                .size(px(12.))
                .text_color(palette.muted)
                .flex_shrink_0(),
        );
    }
    row.child(
        div()
            .text_size(px(11.))
            .line_height(px(14.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(palette.muted)
            .truncate()
            .child(label.to_owned()),
    )
    .into_any_element()
}

fn filter_dropdown_items<'a>(
    items: &[&'a DropdownItem],
    query: &str,
    selected_group: Option<&str>,
    has_pinnable: bool,
) -> Vec<&'a DropdownItem> {
    let tokens: Vec<&str> = query.split_whitespace().collect();
    items
        .iter()
        .copied()
        .filter(|item| {
            if let Some(wanted) = selected_group
                && item.group.as_deref() != Some(wanted)
            {
                return false;
            }
            if tokens.is_empty() {
                if selected_group.is_none() && has_pinnable {
                    return item.pin.as_ref().is_some_and(|pin| pin.pinned);
                }
                return true;
            }
            item_matches_tokens(item, &tokens)
        })
        .collect()
}

fn item_matches_tokens(item: &DropdownItem, tokens: &[&str]) -> bool {
    let label = item.label.to_ascii_lowercase();
    let sub = item
        .subtitle
        .as_deref()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let badge = item
        .badge
        .as_deref()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let group = item
        .group
        .as_deref()
        .unwrap_or_default()
        .to_ascii_lowercase();
    tokens.iter().all(|tok| {
        label.contains(tok)
            || sub.contains(tok)
            || badge.contains(tok)
            || group.contains(tok)
    })
}

fn dropdown_item_colors(item: &DropdownItem, palette: NachoPalette) -> (Hsla, Hsla, Hsla, Hsla) {
    if item.tone == UiTone::Danger {
        return (
            palette.failed_fg,
            palette.failed_fg,
            palette.failed_bg,
            Hsla {
                a: 0.28,
                ..palette.failed_fg
            },
        );
    }
    if item.active || item.tone == UiTone::Accent {
        return (palette.accent, palette.accent, palette.hover, palette.pressed);
    }
    (palette.muted, palette.text, palette.hover, palette.pressed)
}

fn render_dropdown_item(
    rctx: &mut RenderCtx<'_, '_>,
    item: &DropdownItem,
    path: &str,
    idx: usize,
) -> AnyElement {
    let palette = rctx.palette;
    let group_id = SharedString::from(format!("dd-it-grp-{}-{path}-{idx}", item.id));
    let (icon_fg, icon_hover, hover_bg, pressed_bg) = dropdown_item_colors(item, palette);
    let mut row = h_flex()
        .id(SharedString::from(format!("dd-item-{}-{path}-{idx}", item.id)))
        .group(group_id.clone())
        .w_full()
        .min_w_0()
        .items_center()
        .gap_2()
        .px_2p5()
        .py_1p5()
        .rounded(px(7.))
        .bg(if item.active {
            palette.hover
        } else {
            gpui::transparent_black()
        });
    if let Some(icon_name) = item.icon.as_deref() {
        row = row.child(hover_icon_path(
            resolve_icon_path(icon_name),
            13.,
            icon_fg,
            icon_hover,
            group_id,
        ));
    }
    row = append_dropdown_item_meta(row.child(render_dropdown_item_text(item, palette)), item, palette);
    if let Some(pin) = &item.pin {
        row = row.child(render_dropdown_pin_button(rctx, item, pin, path, idx));
    }
    if item.disabled {
        return row.opacity(0.45).into_any_element();
    }
    let req = dropdown_item_req(item);
    row.cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .active(move |s| s.bg(pressed_bg))
        .on_click(rctx.cx.listener(move |this, _, _, cx| {
            this.close_dropdown(cx);
            this.dispatch_ui_action(req.clone(), cx);
        }))
        .into_any_element()
}

fn render_dropdown_pin_button(
    rctx: &mut RenderCtx<'_, '_>,
    item: &DropdownItem,
    pin: &DropdownPin,
    path: &str,
    idx: usize,
) -> AnyElement {
    let palette = rctx.palette;
    let tip = if pin.pinned { "Unpin" } else { "Pin" };
    let color = if pin.pinned {
        palette.pending_fg
    } else {
        Hsla {
            a: 0.45,
            ..palette.muted
        }
    };
    let req = UiActionReq {
        surface_id: format!("pin-{}", item.id),
        plugin_id: item.plugin_id.clone(),
        service: item.service.clone(),
        action_id: pin.action_id.clone(),
        payload: pin.payload.clone(),
    };
    h_flex()
        .id(SharedString::from(format!("dd-pin-{}-{path}-{idx}", item.id)))
        .size(px(22.))
        .rounded(px(5.))
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .text_color(color)
        .hover(move |s| s.bg(palette.pressed).text_color(palette.pending_fg))
        .tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .on_click(rctx.cx.listener(move |this, _, _, cx| {
            cx.stop_propagation();
            this.dispatch_ui_action(req.clone(), cx);
        }))
        .child(Icon::empty().path(resolve_icon_path("star")).size(px(12.)))
        .into_any_element()
}

fn append_dropdown_item_meta(
    mut row: gpui::Stateful<gpui::Div>,
    item: &DropdownItem,
    palette: NachoPalette,
) -> gpui::Stateful<gpui::Div> {
    if let Some(badge) = item.badge.as_deref().filter(|b| !b.trim().is_empty()) {
        row = row.child(
            div()
                .text_xs()
                .font_family("monospace")
                .text_color(palette.muted)
                .flex_shrink_0()
                .child(badge.to_owned()),
        );
    }
    if item.active {
        row = row.child(
            Icon::empty()
                .path("icons/check.svg")
                .size(px(13.))
                .text_color(palette.accent)
                .flex_shrink_0(),
        );
    }
    row
}

fn dropdown_item_req(item: &DropdownItem) -> UiActionReq {
    UiActionReq {
        surface_id: item.id.clone(),
        plugin_id: item.plugin_id.clone(),
        service: item.service.clone(),
        action_id: item.action_id.clone(),
        payload: item.payload.clone(),
    }
}

fn render_dropdown_item_text(item: &DropdownItem, palette: NachoPalette) -> AnyElement {
    let label_color = if item.tone == UiTone::Danger {
        palette.failed_fg
    } else {
        palette.text
    };
    let mut col = v_flex().flex_1().min_w_0().gap_0p5().child(
        div()
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .text_color(label_color)
            .truncate()
            .child(item.label.clone()),
    );
    if let Some(sub) = item.subtitle.as_deref().filter(|s| !s.trim().is_empty()) {
        col = col.child(
            div()
                .text_xs()
                .text_color(palette.muted)
                .truncate()
                .child(sub.to_owned()),
        );
    }
    col.into_any_element()
}

fn text_input_shell(focused: bool, palette: NachoPalette) -> gpui::Div {
    let hover_border = if focused {
        palette.accent
    } else {
        palette.border_strong
    };
    h_flex()
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .items_center()
        .gap_2()
        .px_2p5()
        .py_1p5()
        .rounded(px(8.))
        .bg(palette.code_bg)
        .border_1()
        .border_color(if focused { palette.accent } else { palette.border })
        .hover(move |s| s.border_color(hover_border))
}

fn render_text_input(rctx: &mut RenderCtx<'_, '_>, node: &UiNode) -> AnyElement {
    let UiNode::TextInput {
        field_id,
        placeholder,
        value,
        icon,
        shortcut_hint,
        masked,
        service,
        plugin_id,
        submit_action,
    } = node
    else {
        return div().into_any_element();
    };
    let spec = TextInputSpec {
        field_id,
        placeholder,
        initial_value: value,
        masked: *masked,
        service,
        plugin_id,
        submit_action: submit_action.as_deref(),
    };
    let state = rctx.app.ensure_text_input(&spec, rctx.window, rctx.cx);
    let focused = state.focus_handle(rctx.cx).is_focused(rctx.window);
    let palette = rctx.palette;
    let mut row = text_input_shell(focused, palette);
    if let Some(icon_name) = icon {
        row = row.child(
            Icon::empty()
                .path(format!("icons/{icon_name}.svg"))
                .size(px(14.))
                .text_color(if focused { palette.text } else { palette.muted }),
        );
    }
    let mut input = Input::new(&state)
        .appearance(false)
        .bordered(false)
        .focus_ring(false)
        .with_size(Size::Small);
    if *masked {
        input = input.mask_toggle();
    }
    row = row.child(div().flex_1().min_w_0().child(input));
    if let Some(hint) = shortcut_hint.as_deref().filter(|h| !h.trim().is_empty()) {
        row = row.child(render_shortcut_badge(hint, palette));
    }
    row.into_any_element()
}

fn render_shortcut_badge(hint: &str, palette: NachoPalette) -> AnyElement {
    div()
        .px_1p5()
        .py_0p5()
        .rounded(px(4.))
        .bg(palette.panel)
        .border_1()
        .border_color(palette.border)
        .font_family("monospace")
        .text_xs()
        .text_color(palette.muted)
        .flex_shrink_0()
        .child(hint.to_owned())
        .into_any_element()
}

fn render_composer(rctx: &mut RenderCtx<'_, '_>, node: &UiNode, path: &str) -> AnyElement {
    let UiNode::Composer {
        field_id,
        placeholder,
        service,
        plugin_id,
        action_id,
        supports_attachments,
        attachment_hint,
        bottom_left,
        bottom_right,
    } = node
    else {
        return div().into_any_element();
    };
    let spec = ComposerSpec {
        field_id,
        placeholder,
        service,
        plugin_id,
        action_id,
    };
    rctx.app
        .composer_supports_attachments
        .insert(field_id.clone(), *supports_attachments);
    let state = rctx.app.ensure_composer(&spec, rctx.window, rctx.cx);
    let focused = state.focus_handle(rctx.cx).is_focused(rctx.window);
    let palette = rctx.palette;
    let pending = rctx
        .app
        .composer_attachments
        .get(field_id)
        .cloned()
        .unwrap_or_default();
    let mut left_nodes = vec![render_attach_button(
        rctx,
        field_id,
        *supports_attachments,
        attachment_hint.as_deref(),
    )];
    left_nodes.extend(render_children(rctx, bottom_left, path, "cl"));
    let right_nodes = render_children(rctx, bottom_right, path, "cr");

    let mut box_el = composer_shell(focused, field_id, palette, rctx.cx);
    if !pending.is_empty() {
        box_el = box_el.child(crate::media::render_composer_tray(rctx, field_id, &pending));
        if !*supports_attachments {
            box_el = box_el.child(render_vision_warning(attachment_hint.as_deref(), palette));
        }
    }
    box_el = box_el.child(render_composer_textarea(rctx, &state, field_id, &pending));
    if !left_nodes.is_empty() || !right_nodes.is_empty() {
        box_el = box_el.child(render_composer_footer(left_nodes, right_nodes));
    }
    box_el.into_any_element()
}

fn composer_shell(
    focused: bool,
    field_id: &str,
    palette: NachoPalette,
    cx: &mut gpui::Context<'_, NachoApp>,
) -> gpui::Div {
    let drop_fid = field_id.to_owned();
    v_flex()
        .w_full()
        .rounded(px(16.))
        .bg(palette.card)
        .border_1()
        .border_color(if focused {
            palette.accent
        } else {
            palette.border
        })
        .hover(move |s| {
            if focused {
                s.border_color(palette.accent)
            } else {
                s.border_color(palette.border_strong)
            }
        })
        .shadow_sm()
        .px_4()
        .pt_3p5()
        .pb_2p5()
        .gap_3()
        .on_drop::<ExternalPaths>(cx.listener(move |this, paths: &ExternalPaths, window, cx| {
            this.attach_image_paths(&drop_fid, &paths.0, window, cx);
        }))
}

fn render_composer_textarea(
    rctx: &mut RenderCtx<'_, '_>,
    state: &gpui::Entity<gpui_component::input::TextareaState>,
    field_id: &str,
    pending: &[crate::media::PendingImage],
) -> AnyElement {
    let palette = rctx.palette;
    let token_lookup: HashMap<String, crate::media::TokenImageMeta> = pending
        .iter()
        .map(|item| {
            (
                item.attachment.id.clone(),
                crate::media::TokenImageMeta {
                    name: item.attachment.name.clone(),
                    size_bytes: item.attachment.size_bytes,
                    image: item.image.clone(),
                },
            )
        })
        .collect();
    let paste_view = rctx.cx.entity().clone();
    let paste_fid = field_id.to_owned();
    let click_view = rctx.cx.entity().clone();
    let click_fid = field_id.to_owned();
    let textarea = Textarea::new(state)
        .appearance(false)
        .bordered(false)
        .on_paste(move |clipboard, window, cx| {
            paste_view.update(cx, |this, cx| {
                this.handle_composer_paste(&paste_fid, clipboard, window, cx)
            })
        })
        .token(move |token_ctx, _, _| {
            crate::media::render_inline_token_chip(token_ctx, &token_lookup, palette)
        })
        .on_token_click(move |event, _, cx| {
            let token_id = event.token().id().to_string();
            click_view.update(cx, |this, cx| {
                this.open_composer_lightbox_by_id(&click_fid, &token_id, cx);
            });
        });
    div().w_full().min_h(px(56.)).child(textarea).into_any_element()
}

fn render_attach_button(
    rctx: &mut RenderCtx<'_, '_>,
    field_id: &str,
    enabled: bool,
    hint: Option<&str>,
) -> AnyElement {
    let palette = rctx.palette;
    let fid = field_id.to_owned();
    let hover_group = SharedString::from(format!("attach-btn-{field_id}"));
    let mut btn = h_flex()
        .id(SharedString::from(format!("composer-attach-{field_id}")))
        .group(hover_group.clone())
        .size(px(28.))
        .rounded(px(7.))
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .child(action_button_icon(
            "paperclip",
            14.,
            palette.muted,
            palette.text,
            hover_group,
        ));
    btn = apply_action_tooltip(btn, hint);
    if !enabled {
        return btn.opacity(0.45).into_any_element();
    }
    btn.cursor_pointer()
        .hover(move |s| s.bg(palette.hover))
        .active(move |s| s.bg(palette.pressed))
        .on_mouse_down(MouseButton::Left, |_, window, _| {
            window.prevent_default();
        })
        .on_click(rctx.cx.listener(move |this, _, window, cx| {
            cx.stop_propagation();
            this.prompt_attach_images(fid.clone(), window, cx);
        }))
        .into_any_element()
}

fn render_vision_warning(hint: Option<&str>, palette: NachoPalette) -> AnyElement {
    let msg = hint.unwrap_or("Selected model does not support images");
    h_flex()
        .items_center()
        .gap_1p5()
        .px_2p5()
        .py_1()
        .rounded(px(7.))
        .bg(palette.pending_bg)
        .border_1()
        .border_color(palette.pending_fg)
        .child(
            Icon::empty()
                .path(resolve_icon_path("triangle-alert"))
                .size(px(12.))
                .text_color(palette.pending_fg),
        )
        .child(
            div()
                .text_xs()
                .text_color(palette.pending_fg)
                .child(msg.to_owned()),
        )
        .into_any_element()
}

fn render_composer_footer(
    left_nodes: Vec<AnyElement>,
    right_nodes: Vec<AnyElement>,
) -> AnyElement {
    h_flex()
        .w_full()
        .min_w_0()
        .items_center()
        .justify_between()
        .gap_2()
        .child(h_flex().min_w_0().items_center().gap_1().children(left_nodes))
        .child(
            h_flex()
                .min_w_0()
                .flex_shrink_0()
                .items_center()
                .gap_1p5()
                .children(right_nodes),
        )
        .into_any_element()
}

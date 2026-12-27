use gpui::{
    AnyElement, App, FontWeight, Hsla, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, div, img, px,
};
use gpui_component::tooltip::Tooltip;
use gpui_component::{Icon, h_flex};
use nacho_contracts::ui::{ButtonVariant, UiActionReq, UiNode};
use serde_json::Value;

use crate::app::NachoApp;
use crate::assets::{resolve_color_svg, resolve_icon_path};
use crate::render_anim::ButtonPress;
use crate::theme::{NachoPalette, hsla_to_hex};
use crate::ui_renderer::RenderCtx;

mod style;

pub(crate) use style::BUTTON_SIZE;
pub(super) use style::ButtonStyle;

struct ButtonFace<'a> {
    variant: ButtonVariant,
    style: ButtonStyle,
    scale: f32,
    label: Option<&'a str>,
    icon: Option<&'a str>,
    tooltip: Option<&'a str>,
    name: &'a str,
}

impl ButtonFace<'_> {
    fn shell(
        &self,
        key: &str,
        viewport: crate::render_layout::responsive::Viewport,
    ) -> gpui::Stateful<gpui::Div> {
        let shell = styled_action_shell(
            key.to_owned().into(),
            self.variant,
            self.label.is_none(),
            self.style,
            self.scale,
        );
        let shell = if (viewport.tight()
            || (viewport.single_pane() && self.variant == ButtonVariant::Icon))
            && self.label.is_none()
            && matches!(
                self.variant,
                ButtonVariant::Icon | ButtonVariant::CompactIcon
            ) {
            shell.size(px(40.)).min_w(px(40.)).max_h_full()
        } else if viewport.tight()
            && self.label.is_some()
            && matches!(
                self.variant,
                ButtonVariant::Primary | ButtonVariant::Secondary | ButtonVariant::Danger
            )
        {
            shell.flex_shrink(1.).min_h(px(40.)).px(px(8.))
        } else {
            shell
        };
        let Some(tip) = self.tooltip else {
            return shell;
        };
        let tip = tip.to_owned();
        shell.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
    }
}

fn button_face(node: &UiNode, palette: NachoPalette) -> Option<ButtonFace<'_>> {
    let UiNode::ActionButton {
        variant,
        label,
        icon,
        tooltip,
        action_id,
        ..
    } = node
    else {
        return None;
    };
    let label = label.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let tooltip = tooltip.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let (caption, glyph, fallback) = match variant {
        ButtonVariant::CircleSend => (None, Some("arrow-up"), "Send"),
        ButtonVariant::CircleStop => (None, Some("square"), "Stop"),
        _ => (
            label,
            None,
            match icon.as_deref() {
                Some("x") => "Close",
                Some(name) if !name.contains("<svg") => name,
                _ => action_id.as_str(),
            },
        ),
    };
    Some(ButtonFace {
        variant: *variant,
        style: ButtonStyle::new(*variant, palette),
        scale: 1.,
        label: caption,
        icon: icon.as_deref().or(glyph),
        tooltip: tooltip.or(label),
        name: label.or(tooltip).unwrap_or(fallback),
    })
}

pub(super) fn render_action_button(
    rctx: &mut RenderCtx<'_, '_>,
    node: &UiNode,
    path: &str,
) -> AnyElement {
    #[cfg(feature = "desktop")]
    if let Some((panel, dismiss)) = rctx.app.transient_panel(node) {
        let button = action_button(rctx, &dismiss, path);
        return panel.child(button).into_any_element();
    }
    action_button(rctx, node, path)
}

fn action_button(
    rctx: &mut RenderCtx<'_, '_>,
    node: &UiNode,
    path: &str,
) -> AnyElement {
    let UiNode::ActionButton {
        id,
        variant,
        service,
        plugin_id,
        action_id,
        payload,
        field_ids,
        hold_menu,
        disabled,
        loading,
        ..
    } = node
    else {
        return div().into_any_element();
    };
    if !rctx.app.pane_state.available(service, action_id, payload) {
        return div().into_any_element();
    }
    let Some(mut face) = button_face(node, rctx.palette) else {
        return div().into_any_element();
    };
    let send = *variant == ButtonVariant::CircleSend;
    let circle = send || *variant == ButtonVariant::CircleStop;
    let (pending, spinning) = pending_state(rctx, id, if send { field_ids } else { &[] }, *loading);
    let inactive = *disabled || pending || (send && rctx.app.send_disabled(field_ids, rctx.cx));
    let key = format!("act-{id}-{path}");
    face.style.bg = crate::render_anim::preview::control_fill(key.clone(), face.style.bg, rctx);
    let style = face.style;
    let charging = rctx.app.menus.hold.charging(id);
    let press = (!inactive).then(|| ButtonPress::with_hold(key.clone().into(), charging, rctx.window, rctx.cx));
    face.scale = press.as_ref().map_or(1., |p| p.scale);
    let shell = face.shell(&key, rctx.viewport());
    let el = render_face(rctx, shell, &face, &key, (spinning, inactive));
    let Some(press) = press else {
        let el = el.role(gpui::Role::Button).aria_label(face.name.to_owned());
        if circle {
            let el = el.bg(rctx.palette.hover);
            return super::hold_menu::exiting(rctx, el, id).into_any_element();
        }
        return el.opacity(inactive_opacity(spinning, *disabled)).into_any_element();
    };
    let req = UiActionReq {
        surface_id: id.clone(),
        plugin_id: plugin_id.clone(),
        service: service.clone(),
        action_id: action_id.clone(),
        payload: payload.clone(),
    };
    let el = crate::render_anim::hover_fill(el, style.bg, style.hover_bg, key, rctx);
    let el = style
        .interactive(el.hover(move |s| s.text_color(style.hover_fg)), press)
        .role(gpui::Role::Button)
        .aria_label(face.name.to_owned());
    let el = super::hold_menu::bind(rctx, el, &req, field_ids, hold_menu);
    bind_action_click(rctx, el, *variant, req, field_ids.clone())
}

fn inactive_opacity(spinning: bool, disabled: bool) -> f32 {
    match (spinning, disabled) {
        (true, _) => 0.72,
        (_, true) => 0.45,
        _ => 1.,
    }
}

fn render_face(
    rctx: &mut RenderCtx<'_, '_>,
    mut el: gpui::Stateful<gpui::Div>,
    face: &ButtonFace<'_>,
    key: &str,
    (spinning, inactive): (bool, bool),
) -> gpui::Stateful<gpui::Div> {
    let style = face.style;
    let circle = matches!(
        face.variant,
        ButtonVariant::CircleSend | ButtonVariant::CircleStop
    );
    let color = if inactive && circle {
        rctx.palette.muted
    } else {
        style.icon_fg
    };
    let size = match face.variant {
        ButtonVariant::CompactIcon | ButtonVariant::CircleStop => 12.,
        ButtonVariant::Icon if rctx.viewport().single_pane() => 19.,
        ButtonVariant::CircleSend => 16.,
        _ => 14.,
    } * face.scale;
    if circle {
        el = el.size(rctx.viewport().button_size());
    }
    let overlay = spinning && face.icon.is_none() && face.label.is_some();
    if spinning {
        let spinner = crate::render_anim::mount_spinner_leaf(
            rctx,
            format!("{key}-spin").into(),
            px(size),
            None,
            color,
        );
        el = if overlay {
            el.child(
                h_flex()
                    .absolute()
                    .inset_0()
                    .items_center()
                    .justify_center()
                    .child(spinner),
            )
        } else {
            el.child(spinner)
        };
    } else if let Some(icon) = face.icon {
        if inactive || color == style.hover_fg {
            el = el.child(render_ui_icon(icon, size, color));
        } else {
            let group = SharedString::from(format!("{key}-group"));
            el =
                el.group(group.clone())
                    .child(hover_icon(icon, size, color, style.hover_fg, group));
        }
    }
    if let Some(text) = face.label {
        let label = div().min_w_0().truncate().child(text.to_owned());
        el = el.child(if overlay { label.opacity(0.) } else { label });
    }
    el
}

fn bind_action_click(
    rctx: &mut RenderCtx<'_, '_>,
    el: gpui::Stateful<gpui::Div>,
    variant: ButtonVariant,
    base_req: UiActionReq,
    field_ids: Vec<String>,
) -> AnyElement {
    let circle = matches!(
        variant,
        ButtonVariant::CircleSend | ButtonVariant::CircleStop
    );
    let el = if circle {
        el.on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
    } else {
        el
    };
    el.on_click(rctx.cx.listener(move |this, event, window, cx| {
        cx.stop_propagation();
        if !matches!(event, gpui::ClickEvent::Keyboard(_)) && this.menus.hold.consumed(&base_req.surface_id) {
            return;
        }
        if this.pending_actions.contains(&base_req.surface_id) {
            return;
        }
        #[cfg(feature = "desktop")]
        if base_req.payload["ephemeral_image"].is_object() && field_ids.is_empty() {
            this.toggle_transient(&base_req, cx);
            return;
        }
        let mut req = base_req.clone();
        if circle {
            let is_stop = variant == ButtonVariant::CircleStop;
            return dispatch_circle_action(this, req, (&field_ids, is_stop), window, cx);
        }
        if req.service == "client.input" && req.action_id == "insert" {
            if let (Some(id), Some(text)) = (
                req.payload["field_id"].as_str(),
                req.payload["text"].as_str(),
            ) && let Some(field) = this
                .drafts
                .active
                .get(id)
                .and_then(|k| this.composers.get(k))
            {
                field.update(cx, |state, cx| {
                    let current = state.value();
                    let next = if current.is_empty() {
                        text.to_owned()
                    } else {
                        format!("{current} {text}")
                    };
                    state.set_value(next, window, cx);
                    state.focus(window, cx);
                });
            }
            return;
        }
        if !field_ids.is_empty() {
            req.payload = inject_fields(this, &req.payload, &field_ids, cx);
            this.clear_masked_fields(&field_ids, window, cx);
        }
        this.dispatch_ui_action(req, cx);
    }))
    .into_any_element()
}

pub(crate) fn render_ui_icon(name: &str, size_px: f32, color: Hsla) -> AnyElement {
    if let Some(image) = resolve_color_svg(name, &hsla_to_hex(color)) {
        return img(image)
            .size(px(size_px))
            .flex_shrink_0()
            .into_any_element();
    }
    Icon::empty()
        .path(resolve_icon_path(name))
        .size(px(size_px))
        .text_color(color)
        .flex_shrink_0()
        .into_any_element()
}

pub(super) fn hover_icon_path(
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

pub(super) fn hover_icon(
    name: &str,
    size_px: f32,
    color: Hsla,
    hover_color: Hsla,
    group: SharedString,
) -> AnyElement {
    if let Some(image) = resolve_color_svg(name, &hsla_to_hex(hover_color)) {
        return div()
            .flex()
            .items_center()
            .justify_center()
            .flex_shrink_0()
            .child(img(image).size(px(size_px)).flex_shrink_0())
            .into_any_element();
    }
    hover_icon_path(resolve_icon_path(name), size_px, color, hover_color, group)
}

pub(super) fn styled_action_shell(
    id: SharedString,
    variant: ButtonVariant,
    icon_only: bool,
    style: ButtonStyle,
    scale: f32,
) -> gpui::Stateful<gpui::Div> {
    let el = h_flex()
        .id(id)
        .relative()
        .flex_shrink_0()
        .min_w(px(if variant == ButtonVariant::CompactIcon {
            22.
        } else {
            BUTTON_SIZE
        }))
        .max_w_full()
        .items_center()
        .justify_center()
        .gap(px(4. * scale))
        .bg(style.bg)
        .text_size(px(13. * scale))
        .line_height(px(18.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(style.fg)
        .h(px(BUTTON_SIZE));
    match variant {
        ButtonVariant::CircleSend | ButtonVariant::CircleStop => {
            el.w(px(BUTTON_SIZE)).rounded_full()
        }
        ButtonVariant::CompactIcon if icon_only => el.size(px(22.)).rounded(px(6.)),
        ButtonVariant::CompactIcon => el.h(px(22.)).px(px(6. * scale)).rounded(px(6.)),
        ButtonVariant::SplitPrimary if icon_only => el.w(px(BUTTON_SIZE)).rounded_l(px(8.)),
        ButtonVariant::SplitPrimary => el.px(px(12. * scale)).rounded_l(px(8.)),
        ButtonVariant::SplitMenu => el
            .w(px(BUTTON_SIZE))
            .rounded_r(px(8.))
            .border_l_1()
            .border_color(style.fg.opacity(0.24)),
        _ if icon_only => el.w(px(BUTTON_SIZE)).rounded(px(8.)),
        ButtonVariant::Ghost | ButtonVariant::Icon => el.px(px(8. * scale)).rounded(px(8.)),
        _ => el.px(px(12. * scale)).rounded(px(8.)),
    }
}

pub(crate) fn connection_button(
    id: &'static str,
    (label, disabled): (&'static str, bool),
    palette: NachoPalette,
    window: &mut gpui::Window,
    cx: &mut App,
) -> gpui::Stateful<gpui::Div> {
    let press = (!disabled).then(|| ButtonPress::new(id.into(), window, cx));
    let scale = press.as_ref().map_or(1., |p| p.scale);
    let style = ButtonStyle::new(ButtonVariant::Primary, palette);
    let face =
        styled_action_shell(id.into(), ButtonVariant::Primary, false, style, scale).child(label);
    let Some(press) = press else {
        return face
            .opacity(0.45)
            .role(gpui::Role::Button)
            .aria_label(label);
    };
    let face = if press.held {
        face
    } else {
        face.hover(move |s| s.bg(style.hover_bg))
    };
    style
        .interactive(face, press)
        .flex_shrink_0()
        .role(gpui::Role::Button)
        .aria_label(label)
}

fn pending_state(
    rctx: &RenderCtx<'_, '_>,
    id: &str,
    field_ids: &[String],
    loading: bool,
) -> (bool, bool) {
    let now = std::time::Instant::now();
    let mut ids = std::iter::once(id).chain(field_ids.iter().map(String::as_str));
    let pending = loading
        || ids
            .clone()
            .any(|key| rctx.app.pending_actions.contains(key));
    let spinning = loading || ids.any(|key| rctx.app.shows_pending_spinner(key, now));
    (pending, spinning)
}

pub(super) fn dispatch_circle_action(
    app: &mut NachoApp,
    mut req: UiActionReq,
    (field_ids, is_stop): (&[String], bool),
    window: &mut gpui::Window,
    cx: &mut gpui::Context<NachoApp>,
) {
    if !field_ids.is_empty() {
        if !is_stop && app.send_disabled(field_ids, cx) {
            return;
        }
        req.payload = inject_fields(app, &req.payload, field_ids, cx);
        if !is_stop {
            return app.submit(req, &app.local_fields(field_ids), window, cx);
        }
    }
    app.dispatch_ui_action(req, cx);
}

fn inject_fields(app: &NachoApp, base_payload: &Value, field_ids: &[String], cx: &App) -> Value {
    let fields = app.collect_field_values(field_ids, cx);
    let local = app.local_fields(field_ids);
    let images = app.collect_composer_images(&local);
    let attachments = app.collect_composer_files(&local);
    let mut merged = match base_payload {
        Value::Object(map) => map.clone(),
        _ => serde_json::Map::new(),
    };
    app.voice.inject(&local, &mut merged);
    merged.insert("fields".to_owned(), Value::Object(fields));
    if !images.is_empty()
        && let Ok(val) = serde_json::to_value(&images)
    {
        merged.insert("images".to_owned(), val);
    }
    if !attachments.is_empty()
        && let Ok(val) = serde_json::to_value(&attachments)
    {
        merged.insert("attachments".to_owned(), val);
    }
    Value::Object(merged)
}

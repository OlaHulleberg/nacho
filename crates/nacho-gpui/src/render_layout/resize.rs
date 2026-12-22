use gpui::{
    Context, Div, InteractiveElement as _, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, ParentElement as _, Pixels, SharedString, Styled as _, Window, div, px,
};
use nacho_contracts::ui::{NodeStyle, UiActionReq, WidthResize};

use crate::app::NachoApp;
use crate::ui_renderer::RenderCtx;

pub(crate) struct WidthDrag {
    key: String,
    spec: WidthResize,
    start_x: Pixels,
    start_width: u16,
    width: u16,
}

fn bounded(spec: &WidthResize, width: f32, viewport: Pixels) -> u16 {
    let available = f32::from(viewport);
    let min = f32::from(spec.min_px).min(available * 0.5);
    let max = f32::from(spec.max_px).min(available - f32::from(spec.min_remaining_px));
    width.clamp(min, max.max(min)).round() as u16
}

impl WidthDrag {
    fn at(&self, x: Pixels, viewport: Pixels) -> u16 {
        let desired = f32::from(self.start_width) + f32::from(x - self.start_x);
        bounded(&self.spec, desired, viewport)
    }

    fn commit(self, app: &mut NachoApp, cx: &mut Context<NachoApp>) {
        if self.width == self.start_width {
            return;
        }
        let target = self.spec.on_resize;
        let mut payload = target.payload.as_object().cloned().unwrap_or_default();
        payload.insert("width".into(), self.width.into());
        app.pending_widths.insert(self.key.clone(), self.width);
        app.dispatch_ui_action(
            UiActionReq {
                surface_id: self.key,
                service: target.service,
                plugin_id: target.plugin_id,
                action_id: target.action_id,
                payload: payload.into(),
            },
            cx,
        );
    }
}

pub(super) fn handle(rctx: &mut RenderCtx<'_, '_>, style: &NodeStyle) -> Option<(Div, Div)> {
    let spec = style.resize_width.as_deref()?;
    let key = style.key.as_ref()?;
    let drag = rctx.app.width_drag.as_ref().filter(|d| d.key == *key);
    let desired = drag
        .map(|d| d.width)
        .or_else(|| rctx.app.pending_widths.get(key).copied())
        .or(style.width)?;
    let width = bounded(spec, f32::from(desired), rctx.window.viewport_size().width);
    let frame = div()
        .relative()
        .flex()
        .flex_col()
        .flex_shrink_0()
        .w(px(f32::from(width)));
    let frame = if style.full_height {
        frame.h_full()
    } else {
        frame
    };
    let handle = grip(rctx, key.clone(), spec.clone(), width, drag.is_some());
    Some((frame, handle))
}

fn grip(rctx: &RenderCtx<'_, '_>, key: String, spec: WidthResize, width: u16, active: bool) -> Div {
    let group = SharedString::from(format!("resize-{key}"));
    let line = div()
        .size_full()
        .bg(rctx.palette.accent)
        .opacity(if active { 1. } else { 0. })
        .group_hover(group.clone(), |s| s.opacity(1.));
    div()
        .group(group)
        .absolute()
        .top_0()
        .right(px(-5.))
        .w(px(10.))
        .h_full()
        .px(px(4.))
        .child(line)
        .cursor_col_resize()
        .block_mouse_except_scroll()
        .on_mouse_down(
            MouseButton::Left,
            rctx.cx
                .listener(move |app, ev: &MouseDownEvent, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                    let mut drag = WidthDrag {
                        key: key.clone(),
                        spec: spec.clone(),
                        start_x: ev.position.x,
                        start_width: width,
                        width,
                    };
                    if ev.click_count == 2 {
                        drag.width = spec.default_px;
                        drag.commit(app, cx);
                    } else {
                        app.width_drag = Some(drag);
                    }
                    cx.notify();
                }),
        )
        .on_mouse_up(MouseButton::Left, rctx.cx.listener(finish))
        .on_mouse_up_out(MouseButton::Left, rctx.cx.listener(finish))
}

fn finish(app: &mut NachoApp, ev: &MouseUpEvent, window: &mut Window, cx: &mut Context<NachoApp>) {
    if let Some(mut drag) = app.width_drag.take() {
        drag.width = drag.at(ev.position.x, window.viewport_size().width);
        drag.commit(app, cx);
        cx.notify();
        cx.stop_propagation();
    }
}

pub(crate) fn drag_layer(cx: &Context<NachoApp>) -> Div {
    div()
        .absolute()
        .inset_0()
        .occlude()
        .cursor_col_resize()
        .on_mouse_move(cx.listener(|app, ev: &MouseMoveEvent, window, cx| {
            let Some(drag) = &mut app.width_drag else {
                return;
            };
            if ev.pressed_button != Some(MouseButton::Left) {
                app.width_drag = None;
                cx.notify();
                return;
            }
            let width = drag.at(ev.position.x, window.viewport_size().width);
            if drag.width != width {
                drag.width = width;
                cx.notify();
            }
        }))
        .on_mouse_up(MouseButton::Left, cx.listener(finish))
        .on_mouse_up_out(MouseButton::Left, cx.listener(finish))
}

#[cfg(test)]
mod tests {
    use super::*;
    use nacho_contracts::ui::UiActionTarget;

    #[test]
    fn drag_preserves_grab_offset_and_limits_width_to_available_space() {
        let drag = WidthDrag {
            key: "panel".into(),
            start_x: px(255.),
            start_width: 252,
            width: 252,
            spec: WidthResize {
                min_px: 200,
                max_px: 480,
                min_remaining_px: 400,
                default_px: 252,
                on_resize: UiActionTarget {
                    service: "test".into(),
                    plugin_id: String::new(),
                    action_id: "resize".into(),
                    payload: Default::default(),
                },
            },
        };
        assert_eq!(drag.at(px(300.), px(1200.)), 297);
        assert_eq!(drag.at(px(120.), px(1200.)), 200);
        assert_eq!(drag.at(px(700.), px(1200.)), 480);
        assert_eq!(drag.at(px(700.), px(720.)), 320);
        assert_eq!(drag.at(px(700.), px(320.)), 160);
    }
}

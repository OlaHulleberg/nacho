use std::time::Instant;

use super::{NachoApp, PaneState, RenderCtx, gestures};
use gpui::{
    AnyElement, Context, DispatchPhase, Edges, IntoElement as _, Pixels, ScrollEvent, ScrollSource,
    Styled as _, TouchDragEvent, TouchPhase, Window, canvas,
};
use nacho_contracts::ui::CompactPlacement;

impl NachoApp {
    pub(crate) fn reserve_horizontal(
        &mut self,
        event: &ScrollEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.source == ScrollSource::Touch && event.touch_phase == TouchPhase::Started {
            self.pane_state.horizontal_child = true;
            self.cancel_drawer_gesture(cx);
        }
    }
}

pub(crate) fn gesture_listener(rctx: &RenderCtx<'_, '_>) -> Option<AnyElement> {
    rctx.app.pane_state.drawer_key()?;
    let view = rctx.cx.weak_entity();
    Some(
        canvas(
            |_, _, _| (),
            move |_, _, window, _| {
                let start = view.clone();
                window.on_mouse_event(move |event: &TouchDragEvent, phase, _, cx| {
                    if phase != DispatchPhase::Capture {
                        return;
                    }
                    let _ = start.update(cx, |app, cx| match event.phase {
                        TouchPhase::Started => app.pane_state.touch_start = Some(Instant::now()),
                        TouchPhase::Cancelled => app.cancel_drawer_gesture(cx),
                        _ => {}
                    });
                });
                window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
                    if event.source != ScrollSource::Touch {
                        return;
                    }
                    let _ = view.update(cx, |app, cx| {
                        if phase == DispatchPhase::Capture
                            && event.touch_phase == TouchPhase::Started
                        {
                            app.pane_state.horizontal_child = false;
                        }
                        let dragging = app.pane_state.drawer.dragging();
                        if dragging == (phase == DispatchPhase::Capture) {
                            app.drawer_scroll(event, window, cx);
                        }
                    });
                });
            },
        )
        .absolute()
        .into_any_element(),
    )
}

impl PaneState {
    pub(super) fn drawer_width(&self) -> f32 {
        (self.viewport.width * 0.87).round().clamp(1., 376.)
    }

    fn drawer_key(&self) -> Option<&str> {
        self.primary.as_ref()?;
        self.routes
            .iter()
            .find(|(_, hint)| hint.placement == Some(CompactPlacement::Drawer))
            .map(|(key, _)| key.as_str())
    }

    pub(super) fn drawer_selected(&self) -> bool {
        self.current()
            .is_some_and(|hint| hint.placement == Some(CompactPlacement::Drawer))
    }

    fn begin(&mut self, event: &ScrollEvent, window: &Window, now: Instant) {
        self.drawer.abort(self.drawer_selected());
        if self.active != self.primary && !self.drawer_selected() {
            return;
        }
        if gestures::allowed(
            event.position.x,
            window.viewport_size().width,
            self.viewport.insets,
            self.system_gestures,
        ) {
            self.drawer.start(
                self.touch_start.take().unwrap_or(now),
                self.drawer_selected(),
            );
        }
    }

    fn commit(&mut self, open: bool) {
        if open {
            self.active = self.drawer_key().map(str::to_owned);
        } else {
            if self.active == self.drawer_origin {
                self.drawer_origin = None;
            }
            self.active.clone_from(&self.primary);
        }
    }
}

impl NachoApp {
    pub fn set_system_gesture_insets(&mut self, gestures: Edges<Pixels>, _: &mut Context<Self>) {
        self.pane_state.system_gestures = gestures;
    }

    pub(crate) fn cancel_drawer_gesture(&mut self, cx: &mut Context<Self>) {
        let state = &mut self.pane_state;
        state.touch_start = None;
        if state.drawer.abort(state.drawer_selected()) {
            cx.notify();
        }
    }

    fn drawer_blocked(&self, window: &Window, cx: &Context<Self>) -> bool {
        self.pane_state.horizontal_child
            || self.pane_state.overlay_visible
            || self.width_drag.is_some()
            || self.dropdown.id.is_some()
            || self.menus.context.is_some()
            || self.menus.hold.active()
            || self.lightbox.is_some()
            || self.suggest_popup.is_some()
            || self.any_text_input_focused(window, cx)
    }

    fn drawer_scroll(&mut self, event: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.touch_phase == TouchPhase::Cancelled || self.drawer_blocked(window, cx) {
            self.cancel_drawer_gesture(cx);
            return;
        }
        let state = &mut self.pane_state;
        let now = Instant::now();
        if event.touch_phase == TouchPhase::Started {
            state.begin(event, window, now);
        }
        let delta = event.delta.pixel_delta(window.line_height());
        let geometry = (state.drawer_width(), cx.reduce_motion());
        let commit = state.drawer.update(
            event.touch_phase,
            (delta.x.into(), delta.y.into()),
            now,
            geometry,
        );
        if let Some(open) = commit {
            state.commit(open);
        }
        if commit.is_some() || state.drawer.dragging() {
            cx.stop_propagation();
            cx.notify();
        }
    }
}

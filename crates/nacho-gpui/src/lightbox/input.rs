use gpui::{
    Context, CursorStyle, Div, InteractiveElement as _, KeystrokeEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, PinchEvent, Pixels, Point, ScrollEvent,
    Styled as _, Window, div, prelude::FluentBuilder as _, px,
};

use super::viewport::{Gesture, STEP, Vec2};
use crate::app::NachoApp;

#[derive(Clone, Copy)]
pub(super) enum Command {
    Close,
    Previous,
    Next,
    In,
    Out,
    Actual,
    Fit,
}

pub(super) fn centered(position: Point<Pixels>, window: &Window) -> Vec2 {
    let size = window.viewport_size();
    Vec2::new(
        f32::from(position.x - size.width * 0.5),
        f32::from(position.y - size.height * 0.5),
    )
}

pub(super) fn consume(window: &mut Window, cx: &mut Context<NachoApp>) {
    window.prevent_default();
    cx.stop_propagation();
}

pub(super) fn overlay(cx: &mut Context<NachoApp>, dragging: bool) -> Div {
    div()
        .absolute()
        .inset_0()
        .occlude()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, event: &MouseDownEvent, window, cx| {
                consume(window, cx);
                if let Some(state) = &mut this.lightbox {
                    state
                        .viewport
                        .press(centered(event.position, window), event.click_count == 2);
                    cx.notify();
                }
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(|this, event: &MouseDownEvent, window, cx| {
                consume(window, cx);
                if let Some(state) = &mut this.lightbox {
                    state.menu = (state.viewport.ready()
                        && state.viewport.contains(centered(event.position, window)))
                    .then_some(event.position);
                    cx.notify();
                }
            }),
        )
        .on_mouse_move(cx.listener(NachoApp::lightbox_move))
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(|this, event: &MouseUpEvent, window, cx| {
                consume(window, cx);
                if let Some(state) = &mut this.lightbox {
                    if state.viewport.release(centered(event.position, window)) {
                        this.close_lightbox(cx);
                    }
                    cx.notify();
                }
            }),
        )
        .on_mouse_up_out(
            MouseButton::Left,
            cx.listener(|this, _, window, cx| {
                consume(window, cx);
                this.cancel_lightbox_gesture(cx);
            }),
        )
        .on_scroll(cx.listener(|this, event: &ScrollEvent, window, cx| {
            let dy = f32::from(event.delta.pixel_delta(px(16.)).y);
            let factor = STEP.powf((dy / 48.).clamp(-2., 2.));
            this.zoom_lightbox(factor, event.position, window, cx);
        }))
        .on_pinch(cx.listener(|this, event: &PinchEvent, window, cx| {
            this.zoom_lightbox((1. + event.delta).max(0.01), event.position, window, cx);
        }))
        .when(dragging, |overlay| overlay.cursor(CursorStyle::ClosedHand))
}

impl NachoApp {
    pub(crate) fn cancel_lightbox_gesture(&mut self, cx: &mut Context<Self>) {
        if let Some(state) = &mut self.lightbox {
            state.viewport.gesture = Gesture::Idle;
            cx.notify();
        }
    }

    fn lightbox_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        consume(window, cx);
        let Some(state) = &mut self.lightbox else {
            return;
        };
        if matches!(state.viewport.gesture, Gesture::Idle) {
            return;
        }
        if event.pressed_button == Some(MouseButton::Left) {
            state.viewport.drag(centered(event.position, window));
            cx.notify();
        } else {
            self.cancel_lightbox_gesture(cx);
        }
    }

    fn zoom_lightbox(
        &mut self,
        factor: f32,
        point: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        consume(window, cx);
        if let Some(state) = &mut self.lightbox {
            state.menu = None;
            let view = &mut state.viewport;
            view.zoom_at(view.scale() * factor, centered(point, window));
            cx.notify();
        }
    }

    pub(crate) fn lightbox_key(
        &mut self,
        event: &KeystrokeEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mods = event.keystroke.modifiers;
        if mods.platform || mods.control || mods.alt || mods.function {
            return;
        }
        let command = match event.keystroke.key.as_str() {
            "+" | "=" => Command::In,
            _ if mods.shift => return,
            "-" => Command::Out,
            "0" => Command::Fit,
            "1" => Command::Actual,
            "escape" => Command::Close,
            "left" => Command::Previous,
            "right" => Command::Next,
            _ => return,
        };
        consume(window, cx);
        if matches!(command, Command::Close)
            && self
                .lightbox
                .as_mut()
                .is_some_and(super::LightboxState::dismiss_menu)
        {
            cx.notify();
            return;
        }
        self.lightbox_command(command, cx);
    }

    pub(super) fn lightbox_command(&mut self, command: Command, cx: &mut Context<Self>) {
        let Some(state) = &mut self.lightbox else {
            return;
        };
        state.menu = None;
        let view = &mut state.viewport;
        let center = Vec2::default();
        match command {
            Command::Close => self.close_lightbox(cx),
            Command::Previous => self.step_lightbox(-1, cx),
            Command::Next => self.step_lightbox(1, cx),
            Command::Fit => view.reset(),
            Command::Actual => view.zoom_at(1., center),
            Command::In => view.zoom_at(view.scale() * STEP, center),
            Command::Out => view.zoom_at(view.scale() / STEP, center),
        }
        cx.notify();
    }
}

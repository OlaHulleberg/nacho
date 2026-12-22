use std::cell::Cell;
use std::time::Instant;

use gpui::{
    App, BoxShadow, Div, Entity, FocusHandle, InteractiveElement as _, MouseButton,
    ParentElement as _, Pixels, SharedString, Size, Stateful, StatefulInteractiveElement as _,
    Styled as _, Window, div,
};

use super::{Reveal, Surface, initial_reveal};

const PRESSED_SCALE: f32 = 0.97;

fn press_scale(motion: &mut Reveal, held: bool, reduced: bool, now: Instant) -> f32 {
    if reduced {
        *motion = initial_reveal(Surface::Disclosure, false, now);
        return 1.;
    }
    let progress = motion.advance(held, now, (60, 100));
    1. - (1. - PRESSED_SCALE) * progress
}

struct PressState {
    size: Cell<Size<Pixels>>,
    motion: Cell<Reveal>,
    mouse: Cell<bool>,
    keyboard: Cell<bool>,
    focus: FocusHandle,
}

pub(crate) struct ButtonPress {
    id: SharedString,
    state: Entity<PressState>,
    size: Size<Pixels>,
    focus: FocusHandle,
    focus_visible: bool,
    pub held: bool,
    pub scale: f32,
}

impl ButtonPress {
    pub fn new(id: SharedString, window: &mut Window, cx: &mut App) -> Self {
        let now = Instant::now();
        let state =
            window.use_keyed_state(SharedString::from(format!("press-{id}")), cx, |_, cx| {
                PressState {
                    size: Cell::default(),
                    motion: Cell::new(initial_reveal(Surface::Disclosure, false, now)),
                    mouse: Cell::default(),
                    keyboard: Cell::default(),
                    focus: cx.focus_handle().tab_stop(true),
                }
            });
        let data = state.read(cx);
        let size = data.size.get();
        if !window.is_window_active() {
            data.mouse.set(false);
        }
        let focus = data.focus.clone();
        let focused = window.is_window_active() && focus.is_focused(window);
        let focus_visible = focused && window.last_input_was_keyboard();
        if !focused {
            data.keyboard.set(false);
        }
        let held = data.mouse.get() || data.keyboard.get();
        let mut motion = data.motion.get();
        let scale = press_scale(&mut motion, held, cx.reduce_motion(), now);
        if motion.painted != f32::from(motion.open) {
            window.request_animation_frame();
        }
        data.motion.set(motion);
        Self {
            id,
            state,
            size,
            focus,
            focus_visible,
            held,
            scale,
        }
    }

    pub fn wrap(self, mut face: Stateful<Div>, ring: BoxShadow) -> Stateful<Div> {
        if self.focus_visible {
            face = face.shadow(vec![ring]);
        }
        let state = self.state;
        let mut frame = div()
            .flex()
            .min_w_0()
            .max_w_full()
            .items_center()
            .justify_center();
        if self.scale < 1. && self.size != Size::default() {
            let size = self.size;
            frame = frame.w(size.width).h(size.height);
            face = face
                .min_w_0()
                .w(size.width * self.scale)
                .h(size.height * self.scale);
        } else {
            let measure = state.clone();
            frame = frame.on_children_prepainted(move |children, _, cx| {
                if let Some(bounds) = children.first() {
                    measure.read(cx).size.set(bounds.size);
                }
            });
        }
        let frame = frame
            .id(SharedString::from(format!("target-{}", self.id)))
            .track_focus(&self.focus)
            .child(face);
        bind_press(frame, state)
    }
}

fn bind_press(frame: Stateful<Div>, state: Entity<PressState>) -> Stateful<Div> {
    let down = state.clone();
    let up = state.clone();
    let outside = state.clone();
    let leave = state.clone();
    let key = state.clone();
    frame
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            down.read(cx).mouse.set(true);
            window.refresh();
        })
        .on_mouse_up(MouseButton::Left, move |_, window, cx| {
            up.read(cx).mouse.set(false);
            window.refresh();
        })
        .on_mouse_up_out(MouseButton::Left, move |_, window, cx| {
            if outside.read(cx).mouse.replace(false) {
                window.refresh();
            }
        })
        .on_hover(move |over, window, cx| {
            if !over && leave.read(cx).mouse.replace(false) {
                window.refresh();
            }
        })
        .on_key_down(move |event, window, cx| {
            let stroke = &event.keystroke;
            let activate =
                matches!(stroke.key.as_str(), "space" | "enter") && !stroke.modifiers.modified();
            key.read(cx).keyboard.set(activate);
            window.refresh();
        })
        .on_key_up(move |_, window, cx| {
            state.read(cx).keyboard.set(false);
            window.refresh();
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn press_reaches_97_percent_and_releases_to_full_size() {
        let start = Instant::now();
        let pressed = start + Duration::from_millis(60);
        let released = pressed + Duration::from_millis(100);
        let mut motion = initial_reveal(Surface::Disclosure, false, start);
        assert_eq!(press_scale(&mut motion, true, false, start), 1.);
        assert_eq!(press_scale(&mut motion, true, false, pressed), 0.97);
        assert_eq!(press_scale(&mut motion, false, false, pressed), 0.97);
        assert_eq!(press_scale(&mut motion, false, false, released), 1.);
    }

    #[test]
    fn cancellation_reverses_without_jumping_and_reduced_motion_resets() {
        let start = Instant::now();
        let midway = start + Duration::from_millis(30);
        let mut motion = initial_reveal(Surface::Disclosure, false, start);
        press_scale(&mut motion, true, false, start);
        let scale = press_scale(&mut motion, true, false, midway);
        assert!(scale > 0.97 && scale < 1.);
        assert_eq!(press_scale(&mut motion, false, false, midway), scale);
        assert_eq!(press_scale(&mut motion, true, true, midway), 1.);
        assert_eq!(press_scale(&mut motion, false, false, midway), 1.);
    }
}

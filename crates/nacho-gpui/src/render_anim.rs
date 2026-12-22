mod leaf;
mod offset;
mod press;
mod text;

pub(crate) use press::ButtonPress;

pub use text::{TextPlayback, mount_text};

pub use leaf::{
    REPEAT_MAX_FPS, SpinnerColors, mount_spin_icon_leaf, mount_spinner_leaf,
    mount_spinner_leaf_colored,
};
pub use offset::{column_transition, transition};

use std::time::{Duration, Instant};

use gpui::{
    Animation, AnimationExt as _, AnyElement, IntoElement, ParentElement as _, SharedString,
    Styled, Window, ease_in_out, linear, point, px,
};
use nacho_contracts::ui::{AnimationEasing, AnimationKind, AnimationSpec};

struct Frame<E>(E, gpui::Point<gpui::Pixels>);

impl<E: IntoElement> IntoElement for Frame<E> {
    type Element = AnyElement;

    fn into_element(self) -> Self::Element {
        offset::translate(self.0.into_any_element(), self.1)
    }
}

pub fn apply_animation<E>(el: E, id: SharedString, spec: Option<&AnimationSpec>) -> AnyElement
where
    E: Styled + IntoElement + 'static,
{
    let Some(spec) = spec else {
        return el.into_any_element();
    };
    let anim = build_gpui_animation(spec);
    let kind = spec.kind;
    Frame(el, Default::default())
        .with_animation(id, anim, move |frame, delta| {
            apply_anim_frame(frame.0, kind, delta)
        })
        .into_any_element()
}

fn ease_out(t: f32) -> f32 {
    1. - (1. - t).powi(3)
}

#[derive(Clone, Copy)]
struct Reveal {
    from: f32,
    painted: f32,
    open: bool,
    since: Instant,
}

impl Reveal {
    fn advance(&mut self, open: bool, now: Instant, times: (u64, u64)) -> f32 {
        if open != self.open {
            self.from = self.painted;
            self.since = now;
            self.open = open;
        }
        let duration = Duration::from_millis(if open { times.0 } else { times.1 });
        let t = (now.duration_since(self.since).as_secs_f32() / duration.as_secs_f32()).min(1.);
        self.painted = self.from + (f32::from(open) - self.from) * ease_out(t);
        self.painted
    }
}

pub fn hover_fill(
    el: gpui::Stateful<gpui::Div>,
    base: gpui::Hsla,
    hover: gpui::Hsla,
    key: String,
    rctx: &mut crate::ui_renderer::RenderCtx<'_, '_>,
) -> gpui::Stateful<gpui::Div> {
    use gpui::StatefulInteractiveElement as _;
    let now = Instant::now();
    let state = rctx.window.use_keyed_state(
        SharedString::from(format!("hover-{key}")),
        rctx.cx,
        |_, _| {
            (
                false,
                std::cell::Cell::new(Reveal {
                    from: 0.,
                    painted: 0.,
                    open: false,
                    since: now,
                }),
            )
        },
    );
    let (over, cell) = state.read(rctx.cx);
    let mut reveal = cell.get();
    let delta = if rctx.cx.reduce_motion() {
        f32::from(*over)
    } else {
        reveal.advance(*over, now, (100, 100))
    };
    cell.set(reveal);
    if delta != f32::from(*over) {
        rctx.window.request_animation_frame();
    }
    let fill = hover_color(base, hover, delta);
    el.bg(fill).on_hover(move |hovered, _, cx| {
        state.update(cx, |state, cx| {
            state.0 = *hovered;
            cx.notify();
        })
    })
}

fn hover_color(base: gpui::Hsla, hover: gpui::Hsla, delta: f32) -> gpui::Hsla {
    if base.a == 0. {
        return hover.opacity(delta);
    }
    base.blend(hover.alpha(delta))
        .alpha(base.a + (hover.a - base.a) * delta)
}

pub enum Surface {
    Menu,
    Sheet,
    Disclosure,
}

fn initial_reveal(kind: Surface, open: bool, now: Instant) -> Reveal {
    let start = match kind {
        Surface::Disclosure => f32::from(open),
        Surface::Menu | Surface::Sheet => 0.,
    };
    Reveal {
        from: start,
        painted: start,
        open,
        since: now,
    }
}

pub fn reveal_progress(
    key: String,
    kind: Surface,
    open: bool,
    rctx: &mut crate::ui_renderer::RenderCtx<'_, '_>,
) -> f32 {
    let times = match kind {
        Surface::Menu => (140, 100),
        Surface::Sheet => (180, 140),
        Surface::Disclosure => (160, 120),
    };
    let now = Instant::now();
    let state = rctx
        .window
        .use_keyed_state(SharedString::from(key), rctx.cx, |_, _| {
            std::cell::Cell::new(initial_reveal(kind, open, now))
        });
    let cell = state.read(rctx.cx);
    let mut reveal = cell.get();
    let delta = if rctx.cx.reduce_motion() {
        reveal.from = f32::from(open);
        reveal.painted = reveal.from;
        reveal.open = open;
        reveal.from
    } else {
        reveal.advance(open, now, times)
    };
    cell.set(reveal);
    if delta != f32::from(open) {
        rctx.window.request_animation_frame();
    }
    delta
}

pub fn reveal_height(child: AnyElement, id: SharedString, progress: f32) -> AnyElement {
    if progress >= 1.0 {
        return child;
    }
    gpui_base::MotionReveal::new(id, progress, child).into_any_element()
}

pub fn wrap_exit(
    el: AnyElement,
    key: &str,
    frame: crate::app::exits::ExitFrame,
    window: &mut Window,
) -> AnyElement {
    if frame.phase == crate::app::exits::ExitPhase::Hidden {
        return gpui::div().into_any_element();
    }
    if frame.phase == crate::app::exits::ExitPhase::Animating {
        window.request_animation_frame();
    }
    let shifted = Frame(
        gpui::div().w_full().min_w_0().opacity(frame.opacity).child(el),
        point(px(frame.dx), px(frame.dy)),
    )
    .into_element();
    if frame.collapse {
        gpui_base::MotionReveal::new(SharedString::from(format!("exit-h-{key}")), frame.reveal, shifted)
            .into_any_element()
    } else {
        shifted
    }
}

pub fn reveal<E: Styled + IntoElement>(
    el: E,
    key: String,
    kind: Surface,
    open: bool,
    rctx: &mut crate::ui_renderer::RenderCtx<'_, '_>,
) -> AnyElement {
    let travel = match kind {
        Surface::Menu => 4.,
        Surface::Sheet => 8.,
        Surface::Disclosure => -4.,
    };
    let delta = reveal_progress(key, kind, open, rctx);
    Frame(el.opacity(delta), point(px(0.), px(travel * (1. - delta)))).into_element()
}

fn build_gpui_animation(spec: &AnimationSpec) -> Animation {
    let duration = Duration::from_millis(u64::from(spec.duration_ms.max(16)));
    let mut anim = Animation::new(duration);
    if spec.repeat {
        anim = anim.repeat().with_max_fps(REPEAT_MAX_FPS);
    }
    match spec.easing {
        AnimationEasing::Linear => anim.with_easing(linear),
        AnimationEasing::EaseOut => anim.with_easing(ease_out),
        AnimationEasing::EaseInOut => anim.with_easing(ease_in_out),
    }
}

pub fn entrance<E: Styled + IntoElement>(
    el: E,
    spec: &AnimationSpec,
    since: Option<Instant>,
    window: &mut Window,
) -> AnyElement {
    let Some(since) = since else {
        return el.into_any_element();
    };
    let t = since.elapsed().as_secs_f32() * 1000. / spec.duration_ms.max(16) as f32;
    if t >= 1. {
        return apply_anim_frame(el, spec.kind, 1.).into_element();
    }
    window.request_animation_frame();
    let delta = match spec.easing {
        AnimationEasing::Linear => t,
        AnimationEasing::EaseOut => ease_out(t),
        AnimationEasing::EaseInOut => ease_in_out(t),
    };
    apply_anim_frame(el, spec.kind, delta.max(0.32)).into_element()
}

fn apply_anim_frame<E: Styled + IntoElement>(el: E, kind: AnimationKind, delta: f32) -> Frame<E> {
    let remaining = 1. - delta;
    let (opacity, x, y) = match kind {
        AnimationKind::FadeIn => (delta, 0., 0.),
        AnimationKind::SlideUp => (delta, 0., remaining * 8.),
        AnimationKind::SlideDown => (delta, 0., -remaining * 4.),
        AnimationKind::SlideLeft => (delta, remaining * 8., 0.),
        AnimationKind::SlideRight => (delta, -remaining * 8., 0.),
        AnimationKind::ScaleIn => (delta, 0., remaining * 3.),
        AnimationKind::CollapseOut => (remaining, -delta * 10., -delta * 6.),
        AnimationKind::Spin => (0.60 + 0.40 * ping_pong(delta), 0., 0.),
        AnimationKind::Pulse => (0.50 + 0.50 * ping_pong(delta), 0., 0.),
    };
    Frame(el.opacity(opacity), point(px(x), px(y)))
}

fn ping_pong(delta: f32) -> f32 {
    1.0 - (2.0 * delta - 1.0).abs()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_animation_with_min_duration_and_repeat() {
        let spec = AnimationSpec {
            kind: AnimationKind::FadeIn,
            duration_ms: 4,
            easing: AnimationEasing::EaseOut,
            repeat: true,
            live: false,
        };
        let anim = build_gpui_animation(&spec);
        assert_eq!(anim.duration, Duration::from_millis(16));
        assert!(!anim.oneshot);
        assert_eq!(anim.max_fps, Some(REPEAT_MAX_FPS));
    }

    #[test]
    fn ping_pong_peaks_at_midpoint() {
        assert!((ping_pong(0.0) - 0.0).abs() < f32::EPSILON);
        assert!((ping_pong(0.5) - 1.0).abs() < f32::EPSILON);
        assert!((ping_pong(1.0) - 0.0).abs() < f32::EPSILON);
    }
}

#[cfg(test)]
mod reveal_tests {
    use super::*;

    #[test]
    fn button_hover_interpolates_translucent_fills() {
        let color = gpui::red();
        let base = color.opacity(0.14);
        let hover = color.opacity(0.24);
        for (t, alpha) in [(0., 0.14), (0.5, 0.19), (1., 0.24)] {
            assert!((hover_color(base, hover, t).a - alpha).abs() < 0.001);
        }
        assert_eq!(hover_color(gpui::transparent_black(), hover, 0.5), hover.opacity(0.5));
    }

    #[test]
    fn reversing_a_reveal_continues_at_last_paint() {
        let now = Instant::now();
        let mut reveal = Reveal {
            from: 0.,
            painted: 0.,
            open: true,
            since: now,
        };
        let at = |ms| now + Duration::from_millis(ms);
        let mid = reveal.advance(true, at(80), (160, 120));
        assert_eq!(mid, 0.875);
        assert_eq!(reveal.advance(false, at(90), (160, 120)), mid);
        let returning = reveal.advance(false, at(150), (160, 120));
        assert!(returning < mid);
        assert_eq!(reveal.advance(true, at(155), (160, 120)), returning);
        assert_eq!(reveal.advance(true, at(315), (160, 120)), 1.);
    }

    #[test]
    fn menu_and_sheet_start_from_zero_while_disclosure_starts_settled() {
        let now = Instant::now();
        let menu = initial_reveal(Surface::Menu, true, now);
        let sheet = initial_reveal(Surface::Sheet, true, now);
        let open_disc = initial_reveal(Surface::Disclosure, true, now);
        let closed_disc = initial_reveal(Surface::Disclosure, false, now);
        assert_eq!(menu.from, 0.);
        assert_eq!(sheet.from, 0.);
        assert_eq!(open_disc.from, 1.);
        assert_eq!(closed_disc.from, 0.);
    }
}

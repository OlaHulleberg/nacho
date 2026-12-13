mod offset;
mod stream;

pub use offset::transition;
pub use stream::visible_text;

use std::time::{Duration, Instant};

use gpui::{
    Animation, AnimationExt as _, AnyElement, IntoElement, SharedString, Styled, Window,
    ease_in_out, ease_out_quint, linear, point, px,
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

pub fn apply_collapse_animation<E>(el: E, id: SharedString, duration_ms: u32) -> AnyElement
where
    E: Styled + IntoElement + 'static,
{
    let anim = Animation::new(Duration::from_millis(u64::from(duration_ms.max(16))))
        .with_easing(ease_out_quint());
    Frame(el, Default::default())
        .with_animation(id, anim, |frame, delta| {
            let inv = 1.0 - delta;
            Frame(frame.0.opacity(inv), point(px(0.), px(-5. * delta)))
        })
        .into_any_element()
}

fn build_gpui_animation(spec: &AnimationSpec) -> Animation {
    let duration = Duration::from_millis(u64::from(spec.duration_ms.max(16)));
    let mut anim = Animation::new(duration);
    if spec.repeat {
        anim = anim.repeat();
    }
    match spec.easing {
        AnimationEasing::Linear => anim.with_easing(linear),
        AnimationEasing::EaseOut => anim.with_easing(ease_out_quint()),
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
        AnimationEasing::EaseOut => 1. - (1. - t).powi(3),
        AnimationEasing::EaseInOut => ease_in_out(t),
    };
    apply_anim_frame(el, spec.kind, delta).into_element()
}

fn apply_anim_frame<E: Styled + IntoElement>(el: E, kind: AnimationKind, delta: f32) -> Frame<E> {
    let remaining = 1. - delta;
    let (opacity, x, y) = match kind {
        AnimationKind::FadeIn => (delta, 0., 0.),
        AnimationKind::SlideUp => (delta, 0., remaining * 14.),
        AnimationKind::SlideDown => (delta, 0., -remaining * 5.),
        AnimationKind::SlideLeft => (delta, remaining * 10., 0.),
        AnimationKind::SlideRight => (delta, -remaining * 10., 0.),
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
    }

    #[test]
    fn ping_pong_peaks_at_midpoint() {
        assert!((ping_pong(0.0) - 0.0).abs() < f32::EPSILON);
        assert!((ping_pong(0.5) - 1.0).abs() < f32::EPSILON);
        assert!((ping_pong(1.0) - 0.0).abs() < f32::EPSILON);
    }
}

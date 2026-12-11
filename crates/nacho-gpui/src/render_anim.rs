use std::time::Duration;

use gpui::{
    Animation, AnimationExt as _, AnyElement, IntoElement, SharedString, Styled, ease_in_out,
    ease_out_quint, linear, px,
};
use nacho_contracts::ui::{AnimationEasing, AnimationKind, AnimationSpec};

pub fn apply_animation<E>(
    el: E,
    id: SharedString,
    spec: Option<&AnimationSpec>,
) -> AnyElement
where
    E: Styled + IntoElement + 'static,
{
    let Some(spec) = spec else {
        return el.into_any_element();
    };
    let anim = build_gpui_animation(spec);
    let kind = spec.kind;
    el.with_animation(id, anim, move |el, delta| apply_anim_frame(el, kind, delta))
        .into_any_element()
}

pub fn apply_collapse_animation<E>(el: E, id: SharedString, duration_ms: u32) -> AnyElement
where
    E: Styled + IntoElement + 'static,
{
    let anim = Animation::new(Duration::from_millis(u64::from(duration_ms.max(16))))
        .with_easing(ease_out_quint());
    el.with_animation(id, anim, |el, delta| {
        let inv = 1.0 - delta;
        el.opacity(inv).mt(px(-5.0 * delta))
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

fn apply_anim_frame<E: Styled>(el: E, kind: AnimationKind, delta: f32) -> E {
    match kind {
        AnimationKind::FadeIn => el.opacity(delta),
        AnimationKind::SlideUp => el.opacity(delta).mt(px((1.0 - delta) * 6.0)),
        AnimationKind::SlideDown => el.opacity(delta).mt(px((delta - 1.0) * 5.0)),
        AnimationKind::SlideLeft => el.opacity(delta).ml(px((1.0 - delta) * 10.0)),
        AnimationKind::SlideRight => el.opacity(delta).mr(px((1.0 - delta) * 10.0)),
        AnimationKind::ScaleIn => el.opacity(delta).mt(px((1.0 - delta) * 3.0)),
        AnimationKind::CollapseOut => el
            .opacity(1.0 - delta)
            .ml(px(-delta * 10.0))
            .mt(px(-delta * 6.0)),
        AnimationKind::Spin => el.opacity(0.60 + 0.40 * ping_pong(delta)),
        AnimationKind::Pulse => el.opacity(0.50 + 0.50 * ping_pong(delta)),
    }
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

use std::collections::HashMap;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, AppContext as _, Context, Entity, Hsla, IntoElement, Render, Rgba, SharedString,
    Styled as _, Task, Window, point, px,
};
use nacho_contracts::ui::{NodeStyle, TextMotion, TextMotionKind, UiNode};

use super::{leaf::REPEAT_FRAME_INTERVAL, offset};
use crate::render_content::{text_color, text_element};
use crate::ui_renderer::{RenderCtx, tone_fg};

const MAX_HISTORY: usize = 1024;
const LIMIT: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, PartialEq)]
struct Sample {
    tint: f32,
    opacity: f32,
    y: f32,
}

const REST: Sample = Sample {
    tint: 0.,
    opacity: 1.,
    y: 0.,
};

fn sample(spec: &TextMotion, elapsed: Duration, reduced: bool) -> Sample {
    if elapsed >= LIMIT {
        return REST;
    }
    if reduced {
        return match spec.effect {
            TextMotionKind::TintPulse => Sample { tint: 0.18, ..REST },
            TextMotionKind::TintRise => REST,
        };
    }
    let ms = elapsed.as_millis() as f32 - spec.delay_ms as f32;
    if ms < 0. {
        return REST;
    }
    let t = ms / spec.duration_ms.max(1) as f32;
    match spec.effect {
        TextMotionKind::TintPulse => {
            let ramp = (1. - (t.fract() / 0.4 - 1.).abs()).max(0.);
            let amount = ramp * ramp * (3. - 2. * ramp);
            Sample {
                tint: 0.4 * amount,
                opacity: 1. - 0.06 * amount,
                y: 0.,
            }
        }
        TextMotionKind::TintRise => {
            let remaining = (1. - t / 0.625).max(0.).powi(3);
            Sample {
                tint: 0.68 * (1. - t).max(0.).powi(3),
                opacity: 1. - 0.18 * remaining,
                y: 2. * remaining,
            }
        }
    }
}

fn mix(base: Hsla, highlight: Hsla, amount: f32) -> Hsla {
    let a = base.to_rgb();
    let b = highlight.to_rgb();
    let channel = |x: f32, y: f32| x + amount * (y - x);
    Rgba {
        r: channel(a.r, b.r),
        g: channel(a.g, b.g),
        b: channel(a.b, b.b),
        a: a.a,
    }
    .into()
}

type Identity = (String, TextMotionKind);

struct Playback {
    start: Instant,
    seen: Instant,
    consumed: bool,
}

#[derive(Default)]
pub struct TextPlayback {
    previous: HashMap<String, Option<Identity>>,
    mounted: HashMap<String, Option<Identity>>,
    history: HashMap<(String, Identity), Playback>,
}

impl TextPlayback {
    pub fn begin_frame(&mut self, now: Instant) {
        std::mem::swap(&mut self.previous, &mut self.mounted);
        self.mounted.clear();
        self.history.retain(|(_, (_, effect)), state| {
            let lifetime = if *effect == TextMotionKind::TintPulse {
                LIMIT
            } else {
                Duration::from_secs(3)
            };
            now.duration_since(state.seen) < lifetime
        });
    }

    fn observe(
        &mut self,
        key: &str,
        motion: Option<&TextMotion>,
        now: Instant,
        reduced: bool,
    ) -> Option<Instant> {
        let identity = motion.map(|m| (m.token.clone(), m.effect));
        let prior = self.mounted.insert(key.into(), identity.clone());
        let last = prior.as_ref().or_else(|| self.previous.get(key));
        let identity = identity?;
        let spec = motion?;
        let rise = spec.effect == TextMotionKind::TintRise;
        let id = (key.to_owned(), identity);
        let is_new = !self.history.contains_key(&id);
        if is_new
            && self.history.len() >= MAX_HISTORY
            && let Some(oldest) = self
                .history
                .iter()
                .min_by_key(|(_, p)| p.seen)
                .map(|(k, _)| k.clone())
        {
            self.history.remove(&oldest);
        }
        let playback = self.history.entry(id.clone()).or_insert(Playback {
            start: now,
            seen: now,
            consumed: false,
        });
        playback.seen = now;
        let same = last.and_then(Option::as_ref) == Some(&id.1);
        let elapsed = now.duration_since(playback.start);
        let settled =
            elapsed.as_millis() >= u128::from(spec.delay_ms) + u128::from(spec.duration_ms);
        let can_play = if is_new {
            last.is_some() && !same
        } else {
            same
        };
        if elapsed >= LIMIT || (rise && (reduced || settled || !can_play)) {
            playback.consumed = true;
        }
        (!playback.consumed).then_some(playback.start)
    }
}

struct TextLeaf {
    node: UiNode,
    base: Hsla,
    highlight: Hsla,
    spec: TextMotion,
    start: Instant,
    wake: Option<Task<()>>,
}

impl TextLeaf {
    fn schedule(&mut self, elapsed: Duration, window: &Window, cx: &mut Context<Self>) {
        if cx.reduce_motion()
            || !window.is_visible()
            || !window.is_window_active()
            || elapsed >= LIMIT
        {
            self.wake = None;
            return;
        }
        if self.spec.effect == TextMotionKind::TintRise {
            if elapsed.as_millis()
                < u128::from(self.spec.duration_ms) + u128::from(self.spec.delay_ms)
            {
                window.request_animation_frame();
            }
        } else if self.wake.is_none() {
            self.wake = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(REPEAT_FRAME_INTERVAL).await;
                let _ = this.update(cx, |leaf, cx| {
                    leaf.wake = None;
                    cx.notify();
                });
            }));
        }
    }
}

impl Render for TextLeaf {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let elapsed = self.start.elapsed();
        self.schedule(elapsed, window, cx);
        let frame = sample(&self.spec, elapsed, cx.reduce_motion());
        let color = mix(self.base, self.highlight, frame.tint);
        let label = text_element(&self.node, color).opacity(frame.opacity);
        offset::translate(label.into_any_element(), point(px(0.), px(frame.y)))
    }
}

pub fn mount_text(rctx: &mut RenderCtx<'_, '_>, style: &NodeStyle, node: &UiNode) -> AnyElement {
    let key = style.key.as_deref().unwrap_or_default();
    let motion = style.text_motion.as_deref();
    let base = text_color(node, rctx.palette);
    let start =
        rctx.app
            .text_playback
            .observe(key, motion, Instant::now(), rctx.cx.reduce_motion());
    let (Some(start), Some(spec)) = (start, motion) else {
        return text_element(node, base).into_any_element();
    };
    let highlight = tone_fg(spec.tint, rctx.palette);
    let id = SharedString::from(format!("text-motion-{key}"));
    let holder = rctx.window.use_keyed_state(id, rctx.cx, |window, cx| {
        cx.new(|cx| {
            cx.observe_window_activation(window, |_, _, cx| cx.notify())
                .detach();
            cx.observe_window_visibility(window, |_, _, _, cx| cx.notify())
                .detach();
            TextLeaf {
                node: node.clone(),
                base,
                highlight,
                spec: spec.clone(),
                start,
                wake: None,
            }
        })
    });
    let leaf: Entity<TextLeaf> = holder.read(rctx.cx).clone();
    leaf.update(rctx.cx, |leaf, _| {
        if leaf.spec.effect != spec.effect || leaf.spec.token != spec.token {
            leaf.wake = None;
        }
        leaf.node.clone_from(node);
        leaf.base = base;
        leaf.highlight = highlight;
        leaf.spec.clone_from(spec);
        leaf.start = start;
    });
    leaf.into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use nacho_contracts::ui::UiTone;

    fn motion(effect: TextMotionKind) -> TextMotion {
        let pulse = effect == TextMotionKind::TintPulse;
        TextMotion {
            token: "one".into(),
            effect,
            tint: UiTone::Accent,
            duration_ms: if pulse { 1800 } else { 320 },
            delay_ms: if pulse { 120 } else { 0 },
        }
    }

    #[test]
    fn delayed_pulse_smoothly_returns_to_rest_and_stops() {
        let spec = motion(TextMotionKind::TintPulse);
        let at = |ms| sample(&spec, Duration::from_millis(ms), false);
        for ms in [0, 119, 120, 1560, 1710, 1920, 60000] {
            assert_eq!(at(ms), REST);
        }
        for ms in [840, 2640] {
            let frame = at(ms);
            assert!((frame.tint - 0.4).abs() < 1e-6);
            assert_eq!(frame.opacity, 0.94);
            assert_eq!(frame.y, 0.);
        }
        assert!((at(300).tint - 0.0625).abs() < 1e-6);
        assert_eq!(
            sample(&spec, Duration::ZERO, true),
            Sample { tint: 0.18, ..REST }
        );
    }

    #[test]
    fn rise_uses_two_clocks_and_srgb_channels() {
        let spec = motion(TextMotionKind::TintRise);
        let at = |ms| sample(&spec, Duration::from_millis(ms), false);
        assert_eq!(
            at(0),
            Sample {
                tint: 0.68,
                opacity: 0.82,
                y: 2.
            }
        );
        assert_eq!(at(100).y, 0.25);
        assert_eq!(at(200).opacity, 1.);
        assert_eq!(at(200).y, 0.);
        assert!((at(200).tint - 0.68 * 0.375_f32.powi(3)).abs() < 1e-6);
        assert_eq!(at(320), REST);
        assert_eq!(sample(&spec, Duration::ZERO, true), REST);
        let color = mix(gpui::rgb(0xff0000).into(), gpui::rgb(0x00ff00).into(), 0.5).to_rgb();
        assert!((color.r - 0.5).abs() < 1e-5 && (color.g - 0.5).abs() < 1e-5);
    }

    #[test]
    fn mount_fast_completion_reduced_motion_and_removal_consume_once() {
        let mut history = TextPlayback::default();
        let rise = motion(TextMotionKind::TintRise);
        let start = Instant::now();
        let next = start + Duration::from_millis(100);
        assert!(
            history
                .observe("first", Some(&rise), start, false)
                .is_none()
        );
        history.observe("existing", None, start, false);
        history.observe("reduced", None, start, false);
        history.begin_frame(next);
        assert!(history.observe("first", Some(&rise), next, false).is_none());
        assert_eq!(
            history.observe("existing", Some(&rise), next, false),
            Some(next)
        );
        assert!(
            history
                .observe("reduced", Some(&rise), next, true)
                .is_none()
        );
        history.begin_frame(next);
        assert_eq!(
            history.observe("existing", Some(&rise), next, false),
            Some(next)
        );
        assert!(
            history
                .observe("reduced", Some(&rise), next, false)
                .is_none()
        );
        history.begin_frame(next);
        history.begin_frame(next);
        assert!(
            history
                .observe("existing", Some(&rise), next, false)
                .is_none()
        );
        history.begin_frame(next + Duration::from_secs(4));
        assert!(history.history.is_empty());
    }

    #[test]
    fn repeated_and_rejoined_pulses_preserve_the_clock() {
        let mut history = TextPlayback::default();
        let pulse = motion(TextMotionKind::TintPulse);
        let start = Instant::now();
        let next = start + Duration::from_millis(500);
        assert_eq!(
            history.observe("a", Some(&pulse), start, false),
            Some(start)
        );
        history.begin_frame(next);
        history.begin_frame(next);
        assert_eq!(history.observe("a", Some(&pulse), next, false), Some(start));
        let rise = motion(TextMotionKind::TintRise);
        assert_eq!(history.observe("a", Some(&rise), next, false), Some(next));
        let end = next + Duration::from_millis(320);
        assert_eq!(history.observe("a", Some(&rise), end, false), None);
    }
}

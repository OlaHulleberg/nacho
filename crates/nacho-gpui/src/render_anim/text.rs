use std::collections::HashMap;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, AppContext as _, Context, Entity, Hsla, IntoElement, Render, Rgba, SharedString,
    Styled as _, Task, Window, point, px,
};
use nacho_contracts::ui::{NodeStyle, TextMotion, TextMotionKind, UiNode};

use super::{MotionMode, UNFOCUSED_REPEAT_FRAME_INTERVAL, offset, repeat_frame_interval};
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TextTick {
    Stop,
    Frame,
    Timer(Duration),
}

pub(super) fn next_tick(spec: &TextMotion, elapsed: Duration, mode: MotionMode) -> TextTick {
    if mode == MotionMode::Paused || elapsed >= LIMIT {
        return TextTick::Stop;
    }
    match spec.effect {
        TextMotionKind::TintRise => {
            let total = Duration::from_millis(
                u64::from(spec.duration_ms).saturating_add(u64::from(spec.delay_ms)),
            );
            let remaining = total.saturating_sub(elapsed);
            if remaining.is_zero() {
                return TextTick::Stop;
            }
            match mode {
                MotionMode::Active => TextTick::Frame,
                MotionMode::Throttled => TextTick::Timer(
                    remaining
                        .min(UNFOCUSED_REPEAT_FRAME_INTERVAL)
                        .max(Duration::from_millis(1)),
                ),
                MotionMode::Paused => TextTick::Stop,
            }
        }
        TextMotionKind::TintPulse => {
            let remaining = LIMIT.saturating_sub(elapsed);
            let Some(interval) = repeat_frame_interval(mode) else {
                return TextTick::Stop;
            };
            TextTick::Timer(remaining.min(interval).max(Duration::from_millis(1)))
        }
    }
}

impl TextLeaf {
    fn schedule(&mut self, elapsed: Duration, window: &Window, cx: &mut Context<Self>) {
        let mode = MotionMode::for_window(window, cx);
        match next_tick(&self.spec, elapsed, mode) {
            TextTick::Stop => {
                self.wake = None;
            }
            TextTick::Frame => {
                self.wake = None;
                window.request_animation_frame();
            }
            TextTick::Timer(interval) => {
                if self.wake.is_none() {
                    self.wake = Some(cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(interval).await;
                        let _ = this.update(cx, |leaf, cx| {
                            leaf.wake = None;
                            cx.notify();
                        });
                    }));
                }
            }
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
            cx.observe_window_activation(window, |leaf: &mut TextLeaf, _, cx| {
                leaf.wake = None;
                cx.notify();
            })
            .detach();
            cx.observe_window_visibility(window, |leaf: &mut TextLeaf, _, _, cx| {
                leaf.wake = None;
                cx.notify();
            })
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

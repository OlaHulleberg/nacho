use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, AppContext as _, Context, Corners, Entity, HighlightStyle, Hsla, Image,
    IntoElement, ParentElement as _, Pixels, Render, RenderImage, Rgba, SharedString,
    StyleRefinement, Styled as _, StyledText, Task, Transformation, Window, canvas, div,
    ease_in_out, img, percentage, svg,
};
use gpui_component::h_flex;

use super::ping_pong;
use crate::ui_renderer::RenderCtx;

pub const REPEAT_MAX_FPS: f32 = 30.0;
pub const REPEAT_FRAME_INTERVAL: Duration = Duration::from_millis(33);
const PULSE_DURATION_MS: u64 = 1400;
const SHIMMER_DURATION_MS: u64 = 2200;
const SHIMMER_HALF_CHARS: f32 = 6.0;
const SPIN_ICON_DURATION_MS: u64 = 800;

#[derive(Clone, Copy)]
pub struct SpinnerColors {
    pub label: Hsla,
    pub highlight: Hsla,
}

pub fn clamp_repeat_interval(requested: Duration) -> Duration {
    requested.max(REPEAT_FRAME_INTERVAL)
}

#[derive(Debug, Clone, PartialEq)]
pub struct LeafFrame {
    pub frame_index: usize,
    pub pulse_opacity: f32,
    pub rotation_turns: f32,
    pub shimmer_phase: Option<f32>,
    pub next_delay: Option<Duration>,
}

pub struct LeafClock {
    started_at: Option<Instant>,
    frame_delays_ms: Vec<u64>,
    total_ms: u64,
    spin_duration_ms: u64,
    pulsing: bool,
}

impl LeafClock {
    pub fn for_spinner(frames: Option<&RenderImage>, pulsing: bool) -> Self {
        let mut frame_delays_ms = Vec::new();
        let mut total_ms = 0_u64;
        if let Some(data) = frames {
            let count = data.frame_count();
            frame_delays_ms.reserve(count);
            for ix in 0..count {
                let raw = Duration::from(data.delay(ix)).as_millis();
                let ms = u64::try_from(raw).unwrap_or(33).max(16);
                frame_delays_ms.push(ms);
                total_ms = total_ms.saturating_add(ms);
            }
        }
        Self {
            started_at: None,
            frame_delays_ms,
            total_ms,
            spin_duration_ms: 0,
            pulsing,
        }
    }

    pub fn for_spin_icon(duration_ms: u64) -> Self {
        Self {
            started_at: None,
            frame_delays_ms: Vec::new(),
            total_ms: 0,
            spin_duration_ms: duration_ms.max(33),
            pulsing: false,
        }
    }

    pub fn reset(&mut self) {
        self.started_at = None;
    }

    pub fn sample(&mut self, now: Instant, animate: bool) -> LeafFrame {
        if !animate {
            self.started_at = None;
            return LeafFrame {
                frame_index: 0,
                pulse_opacity: 1.0,
                rotation_turns: 0.0,
                shimmer_phase: None,
                next_delay: None,
            };
        }
        let start = *self.started_at.get_or_insert(now);
        let elapsed_ms =
            u64::try_from(now.saturating_duration_since(start).as_millis()).unwrap_or(u64::MAX);
        let (frame_index, frame_delay) = self.sample_frame(elapsed_ms);
        let pulse_opacity = if self.pulsing {
            let phase = (elapsed_ms % PULSE_DURATION_MS) as f32 / PULSE_DURATION_MS as f32;
            0.86 + 0.14 * ping_pong(ease_in_out(phase))
        } else {
            1.0
        };
        let shimmer_phase = self
            .pulsing
            .then(|| (elapsed_ms % SHIMMER_DURATION_MS) as f32 / SHIMMER_DURATION_MS as f32);
        let rotation_turns = if self.spin_duration_ms > 0 {
            (elapsed_ms % self.spin_duration_ms) as f32 / self.spin_duration_ms as f32
        } else {
            0.0
        };
        let needs_tick =
            self.frame_delays_ms.len() > 1 || self.spin_duration_ms > 0 || self.pulsing;
        let next_delay = needs_tick.then(|| clamp_repeat_interval(frame_delay));
        LeafFrame {
            frame_index,
            pulse_opacity,
            rotation_turns,
            shimmer_phase,
            next_delay,
        }
    }

    fn sample_frame(&self, elapsed_ms: u64) -> (usize, Duration) {
        if self.frame_delays_ms.len() <= 1 || self.total_ms == 0 {
            return (0, REPEAT_FRAME_INTERVAL);
        }
        let mut cursor = elapsed_ms % self.total_ms;
        for (ix, &ms) in self.frame_delays_ms.iter().enumerate() {
            if cursor < ms {
                return (ix, Duration::from_millis(ms));
            }
            cursor -= ms;
        }
        (0, REPEAT_FRAME_INTERVAL)
    }
}

enum LeafVisual {
    Spinner {
        frames: Option<Arc<RenderImage>>,
        fallback: Arc<Image>,
        size: Pixels,
        label: Option<String>,
        colors: SpinnerColors,
    },
    SpinIcon {
        path: SharedString,
        size: Pixels,
        color: Hsla,
    },
}

pub struct AnimatedLeaf {
    visual: LeafVisual,
    clock: LeafClock,
    wake: Option<Task<()>>,
}

impl AnimatedLeaf {
    fn new(
        visual: LeafVisual,
        clock: LeafClock,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe_window_activation(window, |this, _, cx| this.reset(cx))
            .detach();
        cx.observe_window_visibility(window, |this, _, _, cx| this.reset(cx))
            .detach();
        Self {
            visual,
            clock,
            wake: None,
        }
    }

    fn reset(&mut self, cx: &mut Context<Self>) {
        self.wake = None;
        self.clock.reset();
        cx.notify();
    }

    fn schedule_wake(&mut self, delay: Option<Duration>, cx: &mut Context<Self>) {
        let Some(delay) = delay else {
            self.wake = None;
            return;
        };
        if self.wake.is_some() {
            return;
        }
        let interval = clamp_repeat_interval(delay);
        self.wake = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(interval).await;
            let _ = this.update(cx, |leaf, cx| {
                leaf.wake = None;
                cx.notify();
            });
        }));
    }

    fn sync_spinner(&mut self, size: Pixels, label: Option<&str>, colors: SpinnerColors) {
        let pulsing = label.is_some_and(|text| !text.trim().is_empty());
        self.clock.pulsing = pulsing;
        if let LeafVisual::Spinner {
            size: cur_size,
            label: cur_label,
            colors: cur_colors,
            ..
        } = &mut self.visual
        {
            *cur_size = size;
            let next_label = label.filter(|t| !t.trim().is_empty()).map(str::to_owned);
            if *cur_label != next_label {
                *cur_label = next_label;
            }
            *cur_colors = colors;
        }
    }

    fn sync_spin_icon(&mut self, path: SharedString, size: Pixels, color: Hsla) {
        if let LeafVisual::SpinIcon {
            path: cur_path,
            size: cur_size,
            color: cur_color,
        } = &mut self.visual
        {
            *cur_path = path;
            *cur_size = size;
            *cur_color = color;
        }
    }
}

impl Render for AnimatedLeaf {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let animate = !cx.reduce_motion() && window.is_window_active() && window.is_visible();
        let frame = self.clock.sample(Instant::now(), animate);
        self.schedule_wake(frame.next_delay, cx);
        match &self.visual {
            LeafVisual::Spinner {
                frames,
                fallback,
                size,
                label,
                colors,
            } => render_spinner_visual(
                frames.clone(),
                Arc::clone(fallback),
                *size,
                label.as_deref(),
                (*colors, frame),
            ),
            LeafVisual::SpinIcon { path, size, color } => svg()
                .path(path.clone())
                .size(*size)
                .text_color(*color)
                .flex_shrink_0()
                .with_transformation(Transformation::rotate(percentage(frame.rotation_turns)))
                .into_any_element(),
        }
    }
}

fn spinner_icon(
    frames: Option<Arc<RenderImage>>,
    fallback: Arc<Image>,
    size: Pixels,
    frame_index: usize,
) -> AnyElement {
    match frames.filter(|data| data.frame_count() > 0) {
        Some(data) => {
            let idx = frame_index % data.frame_count();
            canvas(
                |_, _, _| {},
                move |bounds, _, window, _| {
                    let _ = window.paint_image(
                        bounds,
                        bounds,
                        Corners::default(),
                        Arc::clone(&data),
                        idx,
                        false,
                    );
                },
            )
            .size(size)
            .flex_shrink_0()
            .into_any_element()
        }
        None => img(fallback).size(size).flex_shrink_0().into_any_element(),
    }
}

fn render_spinner_visual(
    frames: Option<Arc<RenderImage>>,
    fallback: Arc<Image>,
    size: Pixels,
    label: Option<&str>,
    paint: (SpinnerColors, LeafFrame),
) -> AnyElement {
    let (colors, frame) = paint;
    let icon = spinner_icon(frames, fallback, size, frame.frame_index);
    let Some(text) = label.filter(|t| !t.trim().is_empty()) else {
        return icon;
    };
    let label = shimmer_label(text, colors, frame.shimmer_phase);
    h_flex()
        .items_center()
        .gap_2()
        .flex_shrink_0()
        .child(icon)
        .child(
            div()
                .text_xs()
                .whitespace_nowrap()
                .text_color(colors.label)
                .opacity(frame.pulse_opacity)
                .child(label),
        )
        .into_any_element()
}

fn shimmer_label(text: &str, colors: SpinnerColors, phase: Option<f32>) -> StyledText {
    let text: SharedString = text.to_owned().into();
    let Some(phase) = phase else {
        return StyledText::new(text);
    };
    let highlights = shimmer_highlights(&text, phase, colors);
    StyledText::new(text).with_highlights(highlights)
}

fn shimmer_highlights(
    text: &str,
    phase: f32,
    colors: SpinnerColors,
) -> Vec<(std::ops::Range<usize>, HighlightStyle)> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let span = chars.len().saturating_sub(1).max(1) as f32;
    let center = -SHIMMER_HALF_CHARS + phase * (span + SHIMMER_HALF_CHARS * 2.0);
    chars
        .into_iter()
        .enumerate()
        .map(|(index, (start, ch))| {
            let distance = (index as f32 - center).abs();
            let band = (1.0 - distance / SHIMMER_HALF_CHARS).clamp(0.0, 1.0);
            let color = mix_hsla(colors.label, colors.highlight, band.powf(1.6));
            let range = start..start + ch.len_utf8();
            (
                range,
                HighlightStyle {
                    color: Some(color),
                    ..Default::default()
                },
            )
        })
        .collect()
}

fn mix_hsla(base: Hsla, highlight: Hsla, amount: f32) -> Hsla {
    let a = base.to_rgb();
    let b = highlight.to_rgb();
    let channel = |x: f32, y: f32| x + amount * (y - x);
    Rgba {
        r: channel(a.r, b.r),
        g: channel(a.g, b.g),
        b: channel(a.b, b.b),
        a: channel(a.a, b.a),
    }
    .into()
}

fn fixed_size_style(size: Pixels) -> StyleRefinement {
    let mut style = StyleRefinement::default();
    style.size.width = Some(size.into());
    style.size.height = Some(size.into());
    style.flex_shrink = Some(0.0);
    style
}

pub fn mount_spinner_leaf(
    rctx: &mut RenderCtx<'_, '_>,
    key: SharedString,
    size: Pixels,
    label: Option<&str>,
    label_color: Hsla,
) -> AnyElement {
    let colors = SpinnerColors {
        label: label_color,
        highlight: label_color,
    };
    mount_spinner_leaf_colored(rctx, key, size, label, colors)
}

pub fn mount_spinner_leaf_colored(
    rctx: &mut RenderCtx<'_, '_>,
    key: SharedString,
    size: Pixels,
    label: Option<&str>,
    colors: SpinnerColors,
) -> AnyElement {
    let frames = rctx.app.spinner_frames.clone();
    let fallback = Arc::clone(&rctx.app.spinner_image);
    let label_owned = label.filter(|t| !t.trim().is_empty()).map(str::to_owned);
    let has_label = label_owned.is_some();
    let holder = rctx.window.use_keyed_state(key, rctx.cx, |window, cx| {
        let clock = LeafClock::for_spinner(frames.as_deref(), has_label);
        let visual = LeafVisual::Spinner {
            frames,
            fallback,
            size,
            label: label_owned,
            colors,
        };
        cx.new(|cx| AnimatedLeaf::new(visual, clock, window, cx))
    });
    let leaf: Entity<AnimatedLeaf> = holder.read(rctx.cx).clone();
    leaf.update(rctx.cx, |this, _| {
        this.sync_spinner(size, label, colors);
    });
    if has_label {
        leaf.into_any_element()
    } else {
        leaf.cached(fixed_size_style(size)).into_any_element()
    }
}

pub fn mount_spin_icon_leaf(
    rctx: &mut RenderCtx<'_, '_>,
    key: SharedString,
    path: SharedString,
    size: Pixels,
    color: Hsla,
) -> AnyElement {
    let init_path = path.clone();
    let holder = rctx.window.use_keyed_state(key, rctx.cx, |window, cx| {
        let clock = LeafClock::for_spin_icon(SPIN_ICON_DURATION_MS);
        let visual = LeafVisual::SpinIcon {
            path: init_path,
            size,
            color,
        };
        cx.new(|cx| AnimatedLeaf::new(visual, clock, window, cx))
    });
    let leaf: Entity<AnimatedLeaf> = holder.read(rctx.cx).clone();
    leaf.update(rctx.cx, |this, _| {
        this.sync_spin_icon(path, size, color);
    });
    leaf.cached(fixed_size_style(size)).into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::px;

    #[test]
    fn repeat_frame_interval_is_clamped_to_at_least_33ms() {
        assert_eq!(clamp_repeat_interval(Duration::ZERO), REPEAT_FRAME_INTERVAL);
        assert_eq!(
            clamp_repeat_interval(Duration::from_millis(4)),
            REPEAT_FRAME_INTERVAL
        );
        assert_eq!(
            clamp_repeat_interval(Duration::from_millis(16)),
            REPEAT_FRAME_INTERVAL
        );
        assert_eq!(
            clamp_repeat_interval(Duration::from_millis(33)),
            REPEAT_FRAME_INTERVAL
        );
        assert_eq!(
            clamp_repeat_interval(Duration::from_millis(60)),
            Duration::from_millis(60)
        );
    }

    #[test]
    fn leaf_clock_ticks_at_30fps_and_halts_on_reduced_motion() {
        let mut clock = LeafClock {
            started_at: None,
            frame_delays_ms: vec![16; 60],
            total_ms: 960,
            spin_duration_ms: 0,
            pulsing: true,
        };
        let start = Instant::now();
        let first = clock.sample(start, true);
        assert_eq!(first.frame_index, 0);
        assert!(first.shimmer_phase.is_some());
        assert_eq!(first.next_delay, Some(REPEAT_FRAME_INTERVAL));

        let mid = clock.sample(start + Duration::from_millis(33), true);
        assert_eq!(mid.frame_index, 2);
        assert_eq!(mid.next_delay, Some(REPEAT_FRAME_INTERVAL));
        assert!(mid.pulse_opacity > 0.5 && mid.pulse_opacity <= 1.0);
        assert_ne!(mid.shimmer_phase, first.shimmer_phase);

        let paused = clock.sample(start + Duration::from_millis(66), false);
        assert_eq!(paused.frame_index, 0);
        assert!((paused.pulse_opacity - 1.0).abs() < f32::EPSILON);
        assert!(paused.shimmer_phase.is_none());
        assert_eq!(paused.next_delay, None);
    }

    #[test]
    fn spin_icon_leaf_advances_rotation_at_30fps_and_caches_fixed_size() {
        let mut clock = LeafClock::for_spin_icon(800);
        let start = Instant::now();
        let at_quarter = clock.sample(start + Duration::from_millis(200), true);
        assert_eq!(at_quarter.next_delay, Some(REPEAT_FRAME_INTERVAL));
        let half = clock.sample(start + Duration::from_millis(600), true);
        assert!((half.rotation_turns - 0.5).abs() < 0.01);
        let stopped = clock.sample(start + Duration::from_millis(700), false);
        assert_eq!(stopped.next_delay, None);
        assert_eq!(stopped.rotation_turns, 0.0);

        let style = fixed_size_style(px(16.));
        assert_eq!(style.size.width, Some(px(16.).into()));
        assert_eq!(style.size.height, Some(px(16.).into()));
        assert_eq!(style.flex_shrink, Some(0.0));
    }
}

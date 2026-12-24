use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{
    App, EntityId, ListState, Pixels, ScrollDelta, ScrollEvent, ScrollHandle, ScrollSource,
    TouchPhase, Window, px,
};

const SAMPLE_WINDOW: Duration = Duration::from_millis(32);
const FIRST_SAMPLE_LEAD: Duration = Duration::from_millis(4);

#[derive(Clone, Default)]
pub(crate) struct Trackpad(Rc<RefCell<Motion>>);

pub(crate) enum Viewport<'a> {
    List(&'a ListState),
    Area(&'a ScrollHandle),
}

impl Viewport<'_> {
    fn bounds(&self) -> (Pixels, Pixels) {
        match self {
            Self::List(list) => (
                -list.scroll_px_offset_for_scrollbar().y,
                list.max_offset_for_scrollbar().y,
            ),
            Self::Area(handle) => (-handle.offset().y, handle.max_offset().y),
        }
    }

    fn set_top(&self, top: Pixels, target: Pixels) {
        match self {
            Self::List(list) => list.scroll_by(target - top),
            Self::Area(handle) => {
                let mut offset = handle.offset();
                offset.y = -target;
                handle.set_offset(offset);
            }
        }
    }

    fn dragging(&self) -> bool {
        matches!(self, Self::List(list) if list.is_scrollbar_dragging())
    }

    fn following(&self) -> bool {
        matches!(self, Self::List(list) if list.is_following_tail())
    }
}

#[derive(Default)]
struct Motion {
    phased: bool,
    pending: Pixels,
    samples: VecDeque<Sample>,
}

struct Sample {
    at: Instant,
    distance: Pixels,
}

impl Motion {
    fn smooth(&mut self, phase: TouchPhase, cx: &App) -> bool {
        match phase {
            TouchPhase::Started => self.phased = true,
            TouchPhase::Ended | TouchPhase::Cancelled => self.phased = false,
            TouchPhase::Moved => {}
        }
        cfg!(target_os = "linux")
            && !cx.reduce_motion()
            && !self.phased
            && phase == TouchPhase::Moved
    }

    fn push(&mut self, distance: Pixels, now: Instant) {
        let at = if self.samples.is_empty() {
            now - FIRST_SAMPLE_LEAD
        } else {
            now
        };
        self.pending += distance;
        self.samples.push_back(Sample { at, distance });
    }

    fn remaining(&mut self, now: Instant) -> Pixels {
        while self
            .samples
            .front()
            .is_some_and(|s| now.duration_since(s.at) >= SAMPLE_WINDOW)
        {
            self.samples.pop_front();
        }
        self.samples.iter().fold(px(0.), |total, sample| {
            let elapsed = now.duration_since(sample.at);
            total + sample.distance * (1. - elapsed.div_duration_f32(SAMPLE_WINDOW))
        })
    }

    fn clear(&mut self) {
        self.samples.clear();
        self.pending = px(0.);
    }
}

impl Trackpad {
    pub(crate) fn reset(&self) {
        *self.0.borrow_mut() = Motion::default();
    }

    pub(crate) fn scroll(
        &self,
        event: &ScrollEvent,
        viewport: Viewport<'_>,
        view: EntityId,
        cx: &mut App,
    ) {
        let ScrollDelta::Pixels(delta) = event.delta else {
            self.reset();
            return;
        };
        if event.source != ScrollSource::Pointer || viewport.dragging() {
            self.reset();
            return;
        }
        let mut motion = self.0.borrow_mut();
        let smooth = motion.smooth(event.touch_phase, cx);
        if !smooth && matches!(viewport, Viewport::Area(_)) {
            motion.clear();
            return;
        }
        if delta.y == px(0.) {
            return;
        }
        let (top, max) = viewport.bounds();
        if max <= px(0.) {
            motion.clear();
            return;
        }
        let visible = top.min(max);
        let distance = (motion.pending - delta.y).clamp(-visible, max - visible);
        if distance == px(0.) && motion.samples.is_empty() && matches!(viewport, Viewport::Area(_))
        {
            return;
        }
        cx.stop_propagation();
        let reversing = motion.pending != px(0.) && (motion.pending > px(0.)) == (delta.y > px(0.));
        if !smooth || reversing {
            motion.clear();
            if distance != px(0.) {
                viewport.set_top(top, visible + distance);
                cx.notify(view);
            }
        } else if distance != motion.pending {
            if motion.samples.is_empty() {
                cx.notify(view);
            }
            let added = distance - motion.pending;
            motion.push(added, cx.background_executor().now());
        }
    }

    pub(crate) fn advance(&self, viewport: Viewport<'_>, window: &Window, cx: &App) {
        let mut motion = self.0.borrow_mut();
        if motion.samples.is_empty() {
            return;
        }
        if viewport.dragging() || !window.is_visible() {
            motion.clear();
            return;
        }
        let remaining = if cx.reduce_motion() {
            px(0.)
        } else {
            motion.remaining(cx.background_executor().now())
        };
        let step = motion.pending - remaining;
        let (top, max) = viewport.bounds();
        let visible = top.min(max);
        let target = (visible + step).clamp(px(0.), max);
        if !viewport.following() || step.abs() > px(1.) || remaining == px(0.) {
            if target != visible {
                viewport.set_top(top, target);
            }
            motion.pending -= target - visible;
        }
        if remaining == px(0.)
            || (step < px(0.) && target == px(0.))
            || (step > px(0.) && target == max)
        {
            motion.clear();
        } else {
            window.request_animation_frame();
        }
    }
}

use gpui::{Edges, Pixels, TouchPhase, px};
use std::time::Instant;

const TOUCH_SLOP_PX: f32 = 10.;
const AXIS_RATIO: f32 = 1.5;
const OMEGA: f32 = 20.;

pub(super) fn allowed(
    x: Pixels,
    width: Pixels,
    viewport: Edges<Pixels>,
    system: Edges<Pixels>,
) -> bool {
    let left = viewport.left.max(system.left).max(px(32.));
    let right = viewport.right.max(system.right).max(px(32.));
    x >= left && x <= width - right
}

fn rubber_band(extra: f32) -> f32 {
    28. * (1. - 1. / (1. + 0.55 * extra.max(0.) / 28.))
}

#[derive(Clone, Copy)]
struct VelocityTracker {
    last: Instant,
    x: f32,
    velocity: f32,
}

impl VelocityTracker {
    fn update(&mut self, x: f32, now: Instant) {
        let dt = now.duration_since(self.last).as_secs_f32();
        if dt <= 0.0005 {
            return;
        }
        self.velocity = if dt > 0.1 {
            0.
        } else {
            let speed = (x - self.x) / dt;
            self.velocity + (1. - (-dt / 0.04).exp()) * (speed - self.velocity)
        };
        self.last = now;
        self.x = x;
    }

    fn release(self, now: Instant) -> f32 {
        if now.duration_since(self.last).as_secs_f32() > 0.08 {
            0.
        } else {
            self.velocity
        }
    }
}

#[derive(Clone, Copy)]
struct Spring {
    start: Instant,
    x0: f32,
    v0: f32,
    target: f32,
}

impl Spring {
    fn sample(self, now: Instant, width: f32) -> (f32, f32, bool) {
        let t = now.duration_since(self.start).as_secs_f32();
        let c = self.v0 + OMEGA * self.x0;
        let decay = (-OMEGA * t).exp();
        let x = (self.x0 + c * t) * decay;
        let v = (c - OMEGA * (self.x0 + c * t)) * decay;
        if t > 0.6 || (x.abs() * width < 0.5 && v.abs() * width < 10.) {
            (self.target, 0., true)
        } else {
            (self.target + x, v * width, false)
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Debug)]
enum DrawerGesture {
    #[default]
    Idle,
    Pending,
    Dragging,
    Settling,
    Rejected,
}

fn lock(dx: f32, dy: f32, closing: bool) -> DrawerGesture {
    let travel = if closing { -dx } else { dx };
    if travel >= TOUCH_SLOP_PX && travel > dy.abs() * AXIS_RATIO {
        DrawerGesture::Dragging
    } else if dy.abs() >= TOUCH_SLOP_PX || travel <= -TOUCH_SLOP_PX {
        DrawerGesture::Rejected
    } else {
        DrawerGesture::Pending
    }
}

fn release_open(closing: bool, p: f32, v: f32) -> bool {
    if closing {
        !(v < -450. || (p < 0.65 && v <= 250.))
    } else {
        v > 450. || (p > 0.35 && v >= -250.)
    }
}

#[derive(Default)]
pub(super) struct Drawer {
    phase: DrawerGesture,
    spring: Option<Spring>,
    tracker: Option<VelocityTracker>,
    dx: f32,
    dy: f32,
    base: f32,
    position: f32,
    closing: bool,
    pub(super) mounted: bool,
}

impl Drawer {
    pub(super) fn settle(&mut self, open: bool, velocity: f32, now: Instant, width: f32) {
        let target = f32::from(open);
        self.spring = Some(Spring {
            start: now,
            x0: self.position - target,
            v0: velocity / width,
            target,
        });
        self.phase = DrawerGesture::Settling;
        self.tracker = None;
        self.mounted |= open;
    }

    pub(super) fn frame(&mut self, now: Instant, width: f32, reduced: bool) -> (f32, f32, bool) {
        if let Some(spring) = self.spring {
            let (p, _, done) = spring.sample(now, width);
            self.position = if reduced {
                spring.target
            } else {
                p.clamp(0., 1. + 28. / width)
            };
            if done || reduced {
                self.spring = None;
                self.mounted = spring.target == 1.;
                if self.phase == DrawerGesture::Settling {
                    self.phase = DrawerGesture::Idle;
                }
            }
        }
        let p = self.position.min(1.);
        (
            p,
            if reduced {
                0.
            } else {
                (self.position - p) * width
            },
            self.spring.is_some(),
        )
    }

    pub(super) fn start(&mut self, now: Instant, closing: bool) {
        self.dx = 0.;
        self.dy = 0.;
        self.phase = DrawerGesture::Pending;
        self.closing = closing || self.spring.is_some();
        self.tracker = Some(VelocityTracker {
            last: now,
            x: 0.,
            velocity: 0.,
        });
    }

    fn drag(&mut self, now: Instant, width: f32, reduced: bool) {
        if self.phase == DrawerGesture::Pending {
            self.phase = lock(self.dx, self.dy, self.closing);
            if self.phase == DrawerGesture::Dragging {
                self.frame(now, width, reduced);
                self.base = self.position * width;
                if let Some(spring) = self.spring.take()
                    && let Some(tracker) = &mut self.tracker
                {
                    tracker.velocity = spring.sample(now, width).1;
                }
            }
        }
        if let Some(tracker) = &mut self.tracker {
            tracker.update(self.dx, now);
        }
        if self.phase != DrawerGesture::Dragging {
            return;
        }
        let travel = if self.closing {
            (self.dx + TOUCH_SLOP_PX).min(0.)
        } else {
            (self.dx - TOUCH_SLOP_PX).max(0.)
        };
        let distance = self.base + travel;
        let extra = if reduced || self.closing {
            (self.base - width).max(0.).min((distance - width).max(0.))
        } else {
            rubber_band(distance - width)
        };
        self.position = (distance.clamp(0., width) + extra) / width;
    }

    pub(super) fn update(
        &mut self,
        phase: TouchPhase,
        delta: (f32, f32),
        now: Instant,
        geometry: (f32, bool),
    ) -> Option<bool> {
        let (width, reduced) = geometry;
        if !matches!(self.phase, DrawerGesture::Pending | DrawerGesture::Dragging) {
            return None;
        }
        self.dx += delta.0;
        self.dy += delta.1;
        if delta != (0., 0.) {
            self.drag(now, width, reduced);
        }
        if phase != TouchPhase::Ended {
            return None;
        }
        if self.phase != DrawerGesture::Dragging {
            self.phase = DrawerGesture::Idle;
            return None;
        }
        let velocity = self.tracker.map_or(0., |v| v.release(now));
        let open = release_open(self.closing, self.position, velocity);
        self.settle(open, velocity, now, width);
        self.frame(now, width, reduced);
        Some(open)
    }

    pub(super) fn dragging(&self) -> bool {
        self.phase == DrawerGesture::Dragging
    }

    pub(super) fn abort(&mut self, open: bool) -> bool {
        let dragging = self.dragging();
        if dragging {
            self.position = f32::from(open);
            self.mounted = open;
        }
        self.tracker = None;
        self.phase = if self.spring.is_some() {
            DrawerGesture::Settling
        } else {
            DrawerGesture::Idle
        };
        dragging
    }

    #[cfg(test)]
    pub(super) fn rewind(&mut self, start: Instant) {
        if let Some(spring) = &mut self.spring {
            spring.start = start;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use DrawerGesture::*;
    use std::time::Duration;

    #[test]
    fn full_window_guards_are_independent() {
        let viewport = Edges {
            left: px(50.),
            ..Default::default()
        };
        let system = Edges {
            right: px(44.),
            ..Default::default()
        };
        for (x, accept) in [(49., false), (50., true), (356., true), (357., false)] {
            assert_eq!(allowed(px(x), px(400.), viewport, system), accept);
        }
        assert!(!allowed(
            px(31.),
            px(400.),
            Default::default(),
            Default::default()
        ));
    }

    #[test]
    fn directional_lock_latches_with_no_jump() {
        assert_eq!(lock(9., 0., false), Pending);
        assert_eq!(lock(12., 8., false), Pending);
        assert_eq!(lock(15., 10., false), Rejected);
        assert_eq!(lock(-10., 0., false), Rejected);
        assert_eq!(lock(-16., 10., true), Dragging);
        let mut drawer = Drawer::default();
        let now = Instant::now();
        drawer.start(now, false);
        drawer.update(TouchPhase::Started, (10., 0.), now, (200., false));
        assert!(drawer.dragging());
        assert_eq!(drawer.position, 0.);
        drawer.update(TouchPhase::Moved, (100., 0.), now, (200., false));
        assert_eq!(drawer.position, 0.5);
        drawer.abort(false);
        drawer.start(now, false);
        drawer.update(TouchPhase::Started, (4., 10.), now, (200., false));
        drawer.update(TouchPhase::Moved, (120., 0.), now, (200., false));
        assert_eq!(drawer.phase, Rejected);
    }

    #[test]
    fn elastic_response_and_reduced_motion() {
        assert_eq!(rubber_band(0.), 0.);
        assert!((rubber_band(0.01) / 0.01 - 0.55).abs() < 0.001);
        assert!(rubber_band(10000.) < 28.);
        let now = Instant::now();
        let mut drawer = Drawer::default();
        drawer.start(now, false);
        drawer.update(TouchPhase::Started, (320., 0.), now, (200., true));
        assert_eq!(drawer.position, 1.);
        drawer.settle(false, -170., now, 200.);
        assert_eq!(drawer.frame(now, 200., true), (0., 0., false));
    }

    #[test]
    fn velocity_filters_noise_and_discards_pauses() {
        let now = Instant::now();
        let mut v = VelocityTracker {
            last: now,
            x: 0.,
            velocity: 0.,
        };
        v.update(20., now + Duration::from_micros(500));
        assert_eq!(v.velocity, 0.);
        v.update(40., now + Duration::from_millis(40));
        assert!((v.velocity - 632.12).abs() < 0.01);
        assert_eq!(v.release(now + Duration::from_millis(121)), 0.);
        v.update(45., now + Duration::from_millis(150));
        assert_eq!(v.velocity, 0.);
    }

    #[test]
    fn flick_distance_and_reverse_veto() {
        for (p, v, open) in [
            (0.1, 451., true),
            (0.1, 450., false),
            (0.4, -250., true),
            (0.5, -251., false),
            (0.35, 0., false),
        ] {
            assert_eq!(release_open(false, p, v), open);
            assert_eq!(release_open(true, 1. - p, -v), !open);
        }
    }

    #[test]
    fn analytic_spring_handoff_regrab_and_convergence() {
        let now = Instant::now();
        let mut drawer = Drawer {
            position: 0.5,
            ..Default::default()
        };
        drawer.settle(true, 600., now, 300.);
        let spring = drawer.spring.unwrap();
        assert_eq!(spring.sample(now, 300.), (0.5, 600., false));
        let mid = now + Duration::from_millis(75);
        let (p, v, done) = spring.sample(mid, 300.);
        assert!(!done && p > 0.5 && p < 1.);
        drawer.start(mid, true);
        drawer.update(TouchPhase::Started, (-10., 0.), mid, (300., false));
        assert!((drawer.position - p).abs() < 0.0001);
        assert_eq!(drawer.tracker.unwrap().velocity, v);
        assert_eq!(
            spring.sample(now + Duration::from_millis(500), 300.),
            (1., 0., true)
        );
    }
}

pub const MAX_SCALE: f32 = 8.;
pub const STEP: f32 = 1.25;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Vec2 {
    pub x: f32,
    pub y: f32,
}

impl Vec2 {
    pub fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }

    pub fn scaled(self, factor: f32) -> Self {
        Self::new(self.x * factor, self.y * factor)
    }

    fn positive(self) -> bool {
        self.x > 0. && self.y > 0.
    }

    fn moved(self, other: Self) -> bool {
        let delta = self - other;
        delta.x.hypot(delta.y) >= 4.
    }
}

impl std::ops::Add for Vec2 {
    type Output = Self;

    fn add(self, rhs: Self) -> Self {
        Self::new(self.x + rhs.x, self.y + rhs.y)
    }
}

impl std::ops::Sub for Vec2 {
    type Output = Self;

    fn sub(self, rhs: Self) -> Self {
        Self::new(self.x - rhs.x, self.y - rhs.y)
    }
}

#[derive(Clone, Copy, Default)]
enum Zoom {
    #[default]
    Fit,
    Scale(f32),
}

#[derive(Clone, Copy, Default)]
pub enum Gesture {
    #[default]
    Idle,
    Backdrop(Vec2),
    Pan(Vec2),
}

#[derive(Default)]
pub struct LightboxViewport {
    pub stage: Vec2,
    pub natural: Vec2,
    pub pan: Vec2,
    pub gesture: Gesture,
    zoom: Zoom,
}

impl LightboxViewport {
    pub fn resize(&mut self, stage: Vec2, natural: Vec2) {
        self.stage = stage;
        self.natural = natural;
        if !self.ready() {
            if self.dragging() {
                self.gesture = Gesture::Idle;
            }
            return;
        }
        if let Zoom::Scale(z) = self.zoom {
            self.zoom = Zoom::Scale(z.clamp(self.fit(), MAX_SCALE));
        }
        self.clamp_pan();
    }

    pub fn ready(&self) -> bool {
        self.stage.positive() && self.natural.positive()
    }

    pub fn fit(&self) -> f32 {
        if !self.ready() {
            return 1.;
        }
        (self.stage.x / self.natural.x)
            .min(self.stage.y / self.natural.y)
            .min(1.)
    }

    pub fn scale(&self) -> f32 {
        match self.zoom {
            Zoom::Fit => self.fit(),
            Zoom::Scale(z) => z,
        }
    }

    pub fn reset(&mut self) {
        self.zoom = Zoom::Fit;
        self.pan = Vec2::default();
        self.gesture = Gesture::Idle;
    }

    pub fn zoom_at(&mut self, requested: f32, point: Vec2) {
        if !self.ready() || !requested.is_finite() {
            return;
        }
        let next = requested.clamp(self.fit(), MAX_SCALE);
        self.pan = point - (point - self.pan).scaled(next / self.scale());
        self.zoom = Zoom::Scale(next);
        self.clamp_pan();
    }

    fn limits(&self) -> Vec2 {
        let limit = |natural: f32, stage: f32| {
            let display = natural * self.scale();
            let extra = (display - natural * self.fit()) * 0.5;
            extra
                .min(((display - stage) * 0.5).max(0.) + 0.15 * stage)
                .max(0.)
        };
        Vec2::new(
            limit(self.natural.x, self.stage.x),
            limit(self.natural.y, self.stage.y),
        )
    }

    fn clamp_pan(&mut self) {
        let limits = self.limits();
        self.pan.x = self.pan.x.clamp(-limits.x, limits.x);
        self.pan.y = self.pan.y.clamp(-limits.y, limits.y);
    }

    pub fn dragging(&self) -> bool {
        matches!(self.gesture, Gesture::Pan(_))
    }

    pub fn pannable(&self) -> bool {
        let limits = self.limits();
        self.ready() && (limits.x > 0. || limits.y > 0.)
    }

    fn contains(&self, point: Vec2) -> bool {
        let half = self.natural.scaled(self.scale() * 0.5);
        let local = point - self.pan;
        self.ready()
            && point.x.abs() <= self.stage.x * 0.5
            && point.y.abs() <= self.stage.y * 0.5
            && local.x.abs() <= half.x
            && local.y.abs() <= half.y
    }

    pub fn press(&mut self, point: Vec2, double: bool) {
        self.gesture = Gesture::Idle;
        if !self.contains(point) {
            self.gesture = Gesture::Backdrop(point);
        } else if double {
            if self.scale() > self.fit() {
                self.reset();
            } else {
                self.zoom_at(self.fit() * 2., point);
            }
        } else if self.pannable() {
            self.gesture = Gesture::Pan(point);
        }
    }

    pub fn drag(&mut self, point: Vec2) {
        match self.gesture {
            Gesture::Pan(last) => {
                self.pan = self.pan + (point - last);
                self.gesture = Gesture::Pan(point);
                self.clamp_pan();
            }
            Gesture::Backdrop(start) if start.moved(point) => self.gesture = Gesture::Idle,
            _ => {}
        }
    }

    pub fn release(&mut self, point: Vec2) -> bool {
        matches!(std::mem::take(&mut self.gesture), Gesture::Backdrop(start)
            if !start.moved(point) && !self.contains(point))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CENTER: Vec2 = Vec2 { x: 0., y: 0. };

    fn viewport(width: f32, height: f32) -> LightboxViewport {
        let mut view = LightboxViewport::default();
        view.resize(Vec2::new(1000., 750.), Vec2::new(width, height));
        view
    }

    #[test]
    fn small_images_start_sharp_and_pan_at_twice_fit() {
        let mut view = viewport(270., 55.);
        assert_eq!(view.scale(), 1.);
        assert!(!view.pannable());
        view.press(Vec2::new(20., 10.), true);
        assert_eq!(view.scale(), 2.);
        assert_eq!(view.pan, Vec2::new(-20., -10.));
        view.press(CENTER, false);
        view.drag(Vec2::new(500., 500.));
        assert_eq!(view.pan, Vec2::new(135., 27.5));
        view.drag(Vec2::new(499., 498.));
        assert_eq!(view.pan, Vec2::new(134., 25.5));
        assert!(!view.release(Vec2::new(-400., 0.)));
        view.press(CENTER, true);
        assert_eq!(view.scale(), 1.);
        assert_eq!(view.pan, CENTER);
    }

    #[test]
    fn actual_size_and_cursor_anchor_are_absolute() {
        let mut view = viewport(4000., 3000.);
        assert_eq!(view.scale(), 0.25);
        let cursor = Vec2::new(-125., 50.);
        view.zoom_at(1., cursor);
        assert_eq!(view.scale(), 1.);
        assert_eq!(view.pan, Vec2::new(375., -150.));
        view.zoom_at(2., cursor);
        assert_eq!(view.pan, Vec2::new(875., -350.));
        view.zoom_at(20., CENTER);
        assert_eq!(view.scale(), 8.);
        view.zoom_at(0., cursor);
        assert_eq!(view.scale(), view.fit());
        assert_eq!(view.pan, CENTER);
    }

    #[test]
    fn narrow_axis_keeps_overlap_and_resize_respects_mode() {
        let mut view = viewport(4000., 400.);
        view.resize(Vec2::new(2000., 750.), view.natural);
        assert_eq!(view.scale(), 0.5);
        view.zoom_at(2., CENTER);
        view.press(CENTER, false);
        view.drag(Vec2::new(1e6, -1e6));
        assert_eq!(view.pan, Vec2::new(3000., -137.5));
        view.resize(Vec2::new(4000., 2000.), view.natural);
        assert_eq!(view.scale(), 2.);
        assert_eq!(view.pan.x, 2000.);
        view.zoom_at(1., CENTER);
        view.resize(Vec2::new(1000., 750.), view.natural);
        assert_eq!(view.scale(), 1.);
        view.zoom_at(0.5, CENTER);
        view.resize(Vec2::new(4000., 750.), view.natural);
        assert_eq!(view.scale(), 1.);
        assert_eq!(view.pan, CENTER);
    }

    #[test]
    fn dismissal_requires_a_stationary_backdrop_gesture() {
        let mut view = viewport(100., 100.);
        let start = Vec2::new(51., 0.);
        view.press(start, false);
        assert!(!view.release(Vec2::new(49., 0.)));
        view.press(start, false);
        view.drag(Vec2::new(55., 0.));
        assert!(!view.release(start));
        view.press(start, false);
        assert!(view.release(Vec2::new(53., 2.)));
    }

    #[test]
    fn missing_dimensions_disable_zoom() {
        let mut view = viewport(0., 300.);
        view.zoom_at(2., CENTER);
        assert!(!view.ready());
        assert_eq!(view.scale(), 1.);
        view.resize(CENTER, Vec2::new(4000., 3000.));
        assert!(!view.pannable());
        assert!(view.scale().is_finite());
    }

    #[test]
    fn gallery_wrap_clears_gestures_and_zoom() {
        use crate::{lightbox::LightboxState, media::LightboxEntry};
        let entry = LightboxEntry {
            name: String::new(),
            size_bytes: 0,
            image: gpui::Image::from_bytes(gpui::ImageFormat::Png, Vec::new()).into(),
        };
        let mut state = LightboxState::new(vec![entry; 3], 0);
        state.viewport = viewport(270., 55.);
        state.viewport.zoom_at(2., Vec2::new(15., 0.));
        state.viewport.press(CENTER, false);
        state.step(-1);
        assert_eq!(state.index, 2);
        assert!(!state.viewport.dragging());
        assert_eq!(state.viewport.pan, CENTER);
        state
            .viewport
            .resize(Vec2::new(1000., 750.), Vec2::new(4000., 3000.));
        assert_eq!(state.viewport.scale(), 0.25);
        state.step(1);
        assert_eq!(state.index, 0);
    }
}

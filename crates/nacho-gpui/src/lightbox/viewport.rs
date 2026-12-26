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

    pub(super) fn contains(&self, point: Vec2) -> bool {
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

mod clock;
mod pixels;

use self::clock::{Clock, Frame, Timeline};
use self::pixels::Layers;
use crate::render_anim::MotionMode;
use crate::ui_renderer::RenderCtx;
use gpui::{
    AppContext as _, Bounds, Context, Corners, Entity, IntoElement, Pixels, Render, RenderImage,
    SharedString, Styled as _, Task, Window, canvas, px,
};
use nacho_contracts::ui::{ImageFit, ImagePatchAtlas};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

#[derive(Clone, Default)]
pub struct Activity {
    paused: Rc<Cell<bool>>,
    generation: Rc<Cell<u64>>,
    decoded: Rc<RefCell<HashMap<u64, std::rc::Weak<Layers>>>>,
}

impl Activity {
    fn layers(&self, key: u64, bytes: &[u8], spec: &ImagePatchAtlas) -> Option<Rc<Layers>> {
        let mut cache = self.decoded.borrow_mut();
        cache.retain(|_, entry| entry.strong_count() != 0);
        if let Some(layers) = cache.get(&key).and_then(std::rc::Weak::upgrade) {
            return Some(layers);
        }
        let layers = Rc::new(Layers::decode(bytes, spec)?);
        cache.insert(key, Rc::downgrade(&layers));
        Some(layers)
    }

    pub fn pause(&self, paused: bool) {
        if self.paused.replace(paused) != paused {
            self.reset();
        }
    }

    pub fn reset(&self) {
        self.generation.set(self.generation.get().wrapping_add(1));
    }
}

struct Texture {
    size: (u32, u32),
    frame: Frame,
    image: Arc<RenderImage>,
}

struct Player {
    layers: Rc<Layers>,
    timeline: Timeline,
    spec: ImagePatchAtlas,
    fit: ImageFit,
    radius: Pixels,
    activity: Activity,
    generation: u64,
    clock: Clock,
    wake: Option<(Instant, Task<()>)>,
    texture: Option<Texture>,
}

pub fn mount(
    rctx: &mut RenderCtx<'_, '_>,
    spec: &ImagePatchAtlas,
    source: &gpui::Image,
    path: &str,
    geometry: (ImageFit, Option<u16>),
) -> Option<gpui::AnyElement> {
    let mut hash = DefaultHasher::new();
    source.id.hash(&mut hash);
    spec.rgba_base64.hash(&mut hash);
    (
        spec.source_width,
        spec.source_height,
        spec.atlas_width,
        spec.atlas_height,
    )
        .hash(&mut hash);
    let pixels = hash.finish();
    for frame in &spec.frames {
        (
            frame.atlas_x,
            frame.atlas_y,
            frame.x,
            frame.y,
            frame.width,
            frame.height,
        )
            .hash(&mut hash);
    }
    for hold in &spec.timeline {
        (hold.frame, hold.hold_ms).hash(&mut hash);
    }
    let key = SharedString::from(format!("atlas-{path}-{}-{:?}", hash.finish(), geometry));
    let activity = rctx.app.activity.clone();
    let holder = rctx.window.use_keyed_state(key, rctx.cx, |window, cx| {
        let timeline = Timeline::new(spec)?;
        if !pixels::valid_rects(spec) {
            return None;
        }
        let layers = activity.layers(pixels, source.bytes(), spec)?;
        Some(cx.new(|cx| Player::new((timeline, layers), spec, activity, window, cx)))
    });
    let view: Entity<Player> = holder.read(rctx.cx).clone()?;
    if &view.read(rctx.cx).spec != spec {
        return None;
    }
    view.update(rctx.cx, |player, _| {
        player.fit = geometry.0;
        player.radius = px(f32::from(geometry.1.unwrap_or_default()));
    });
    Some(view.into_any_element())
}

impl Player {
    fn new(
        data: (Timeline, Rc<Layers>),
        spec: &ImagePatchAtlas,
        activity: Activity,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe_window_activation(window, |this, _, cx| this.reschedule(cx))
            .detach();
        cx.observe_window_visibility(window, |this, visibility, _, cx| {
            if visibility.is_visible() {
                this.reschedule(cx);
            } else {
                this.reset(cx);
            }
        })
        .detach();
        cx.on_release_in(window, |this, window, _| this.release(window))
            .detach();
        Self {
            timeline: data.0,
            layers: data.1,
            spec: spec.clone(),
            activity,
            generation: 0,
            clock: Clock::default(),
            fit: ImageFit::default(),
            radius: px(0.),
            wake: None,
            texture: None,
        }
    }

    fn release(&mut self, window: &mut Window) {
        if let Some(old) = self.texture.take() {
            let _ = window.drop_image(old.image);
        }
    }

    fn reschedule(&mut self, cx: &mut Context<Self>) {
        self.wake = None;
        cx.notify();
    }

    fn reset(&mut self, cx: &mut Context<Self>) {
        self.wake = None;
        self.clock = Clock::default();
        cx.notify();
    }

    fn advance(&mut self, visible: bool, window: &Window, cx: &mut Context<Self>) -> Frame {
        let mode = MotionMode::resolve(
            visible && window.is_visible() && !self.activity.paused.get(),
            window.is_window_active(),
            cx.reduce_motion(),
        );
        if self.generation != self.activity.generation.get() {
            self.clock = Clock::default();
            self.generation = self.activity.generation.get();
        }
        let now = Instant::now();
        let (frame, next) = self.clock.sample(&self.timeline, now, mode);
        if self.wake.as_ref().map(|w| w.0) != next {
            self.wake = next.map(|at| {
                let timer = cx
                    .background_executor()
                    .timer(at.saturating_duration_since(now));
                (
                    at,
                    cx.spawn(async move |this, cx| {
                        timer.await;
                        let _ = this.update(cx, |_, cx| cx.notify());
                    }),
                )
            });
        }
        frame
    }

    fn prepare(
        &mut self,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Arc<RenderImage>> {
        let scale = window.scale_factor();
        let snap = |v: Pixels| (f32::from(v) * scale).round();
        let w = (snap(bounds.right()) - snap(bounds.left())) as u32;
        let h = (snap(bounds.bottom()) - snap(bounds.top())) as u32;
        let size = (w, h);
        let visible = !bounds.is_empty()
            && bounds.intersects(&window.content_mask().bounds)
            && w > 0
            && h > 0
            && u64::from(w) * u64::from(h) <= 16_777_216;
        let frame = self.advance(visible, window, cx);
        if !visible {
            return None;
        }
        if let Some(t) = &self.texture
            && t.size == size
            && t.frame == frame
        {
            return Some(t.image.clone());
        }
        self.release(window);
        let patch = frame.and_then(|ix| self.spec.frames.get(usize::from(ix)));
        let pixels = self.layers.render(patch, self.fit, size);
        let image = Arc::new(RenderImage::new(vec![image::Frame::new(pixels)]));
        self.texture = Some(Texture {
            frame,
            size,
            image: image.clone(),
        });
        Some(image)
    }
}

impl Render for Player {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity();
        let radii = Corners::all(self.radius);
        canvas(
            move |bounds, window, cx| view.update(cx, |this, cx| this.prepare(bounds, window, cx)),
            move |bounds, image, window, _| {
                if let Some(image) = image {
                    let _ = window.paint_image(bounds, bounds, radii, image, 0, false);
                }
            },
        )
        .size_full()
    }
}

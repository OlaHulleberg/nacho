mod controls;
mod input;
mod menu;
mod viewport;

use std::{sync::Arc, time::Duration};

use gpui::{
    Animation, AnimationExt as _, AnyElement, Context, CursorStyle, InteractiveElement as _,
    IntoElement, ObjectFit, ParentElement as _, Pixels, Point, RenderImage, Styled as _,
    StyledImage as _, Window, div, img, prelude::FluentBuilder as _, px,
};

use crate::{
    app::{NachoApp, focus::Layer},
    media::LightboxEntry,
    theme::NachoPalette,
};
use viewport::{LightboxViewport, Vec2};

const TOP: f32 = 72.;

pub struct LightboxState {
    images: Vec<LightboxEntry>,
    index: usize,
    viewport: LightboxViewport,
    menu: Option<Point<Pixels>>,
}

impl LightboxState {
    pub fn new(images: Vec<LightboxEntry>, index: usize) -> Self {
        Self {
            index: index.min(images.len().saturating_sub(1)),
            images,
            menu: None,
            viewport: LightboxViewport::default(),
        }
    }

    pub fn dismiss_menu(&mut self) -> bool {
        self.menu.take().is_some()
    }

    pub fn step(&mut self, delta: isize) {
        let count = self.images.len() as isize;
        if count > 1 {
            self.menu = None;
            self.index = (self.index as isize + delta).rem_euclid(count) as usize;
            self.viewport = LightboxViewport::default();
        }
    }

    pub fn render(
        &mut self,
        palette: NachoPalette,
        layer: &Layer,
        window: &mut Window,
        cx: &mut Context<NachoApp>,
    ) -> AnyElement {
        let Some(entry) = self.images.get(self.index) else {
            return div().into_any_element();
        };
        let decoded = Arc::clone(&entry.image).use_render_image(window, cx);
        let natural = decoded
            .as_ref()
            .map(|image| {
                let size = image.size(0);
                Vec2::new(u32::from(size.width) as f32, u32::from(size.height) as f32)
            })
            .unwrap_or_default();
        let side = if self.images.len() > 1 { 64. } else { 24. };
        let size = window.viewport_size();
        let stage = Vec2::new(
            (f32::from(size.width) - 2. * side).max(0.),
            (f32::from(size.height) - 2. * TOP).max(0.),
        );
        self.viewport.resize(stage, natural);
        let backdrop = div().absolute().inset_0().bg(palette.canvas.opacity(0.96));
        let backdrop = if cx.reduce_motion() {
            backdrop.into_any_element()
        } else {
            backdrop
                .with_animation(
                    "lightbox-fade",
                    Animation::new(Duration::from_millis(140)),
                    |el, t| el.opacity(t),
                )
                .into_any_element()
        };
        let menu = self
            .menu
            .filter(|_| self.viewport.ready())
            .map(|pos| menu::overlay(pos, (entry, decoded.clone()), palette, size, cx));
        input::overlay(cx, self.viewport.dragging())
            .track_focus(&layer.scope)
            .child(layer.boundary(false))
            .child(backdrop)
            .child(
                div()
                    .absolute()
                    .left(px(side))
                    .top(px(TOP))
                    .w(px(stage.x))
                    .h(px(stage.y))
                    .when(self.viewport.pannable(), |stage| stage.overflow_hidden())
                    .child(self.frame(entry, decoded, palette)),
            )
            .children(self.controls(entry, palette, cx))
            .children(menu)
            .child(layer.boundary(true))
            .into_any_element()
    }

    fn frame(
        &self,
        entry: &LightboxEntry,
        decoded: Option<Arc<RenderImage>>,
        palette: NachoPalette,
    ) -> AnyElement {
        let view = &self.viewport;
        let Some(image) = decoded.filter(|_| view.ready()) else {
            return img(Arc::clone(&entry.image))
                .size_full()
                .object_fit(ObjectFit::ScaleDown)
                .with_loading(move || placeholder("Loading…", palette))
                .with_fallback(move || placeholder("Image unavailable", palette))
                .id(("lightbox-loading", entry.image.id()))
                .into_any_element();
        };
        let size = view.natural.scaled(view.scale());
        let origin = (view.stage - size).scaled(0.5) + view.pan;
        let fit = view.scale() <= view.fit();
        let radius = px(if fit { 6. } else { 0. });
        let mut frame = div()
            .absolute()
            .left(px(origin.x - 1.))
            .top(px(origin.y - 1.))
            .w(px(size.x + 2.))
            .h(px(size.y + 2.))
            .bg(palette.panel)
            .rounded(radius)
            .child(
                img(image)
                    .id(("lightbox-image", entry.image.id()))
                    .size_full()
                    .rounded(radius)
                    .object_fit(ObjectFit::Contain),
            );
        if fit {
            frame = frame.shadow_md();
        }
        if view.pannable() && !view.dragging() {
            frame = frame.cursor(CursorStyle::OpenHand);
        }
        frame.into_any_element()
    }
}

fn placeholder(label: &'static str, palette: NachoPalette) -> AnyElement {
    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .text_color(palette.muted)
        .text_size(px(12.))
        .child(label)
        .into_any_element()
}

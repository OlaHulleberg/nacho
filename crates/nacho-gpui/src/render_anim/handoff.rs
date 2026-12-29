use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, Bounds, Div, InteractiveElement as _, IntoElement, ParentElement as _, Pixels,
    Styled as _, div, px,
};
use gpui_component::v_flex;
use nacho_contracts::ui::{NodeStyle, UiNode};

use crate::ui_renderer::{RenderCtx, render_children};

const MAX_ROWS: usize = 4;
const MAX_HEIGHT: f32 = 120.;

#[derive(Clone, Debug)]
struct Group {
    bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    duration: Duration,
    since: Option<Instant>,
}

#[derive(Debug, Default)]
pub(crate) struct Handoffs {
    previous: HashMap<String, Group>,
    current: HashMap<String, Group>,
}

impl Handoffs {
    pub fn begin_frame(&mut self) {
        std::mem::swap(&mut self.previous, &mut self.current);
        self.current.clear();
    }

    fn advance(&mut self, id: &str, count: usize, now: Instant) -> Option<Fold> {
        let group = self.previous.get_mut(id)?;
        let height = group.bounds.get()?.size.height;
        let elapsed = now.saturating_duration_since(*group.since.get_or_insert(now));
        if elapsed >= group.duration {
            return None;
        }
        self.current.insert(id.into(), group.clone());
        let t = elapsed.as_secs_f32() / group.duration.as_secs_f32();
        let compact = count <= MAX_ROWS && height <= px(MAX_HEIGHT);
        Some(Fold::sample(t, compact.then_some(height)))
    }
}

pub(crate) fn source(el: Div, style: &NodeStyle, rctx: &mut RenderCtx<'_, '_>) -> Div {
    let Some(spec) = &style.label_handoff else {
        return el;
    };
    if rctx.cx.reduce_motion() {
        return el;
    }
    let group = rctx
        .app
        .exits
        .handoffs
        .current
        .entry(spec.target_id.clone())
        .or_insert_with(|| Group {
            bounds: Rc::default(),
            duration: Duration::from_millis(spec.duration_ms.into()),
            since: None,
        });
    let bounds = group.bounds.clone();
    el.on_children_prepainted(move |children, window, _| {
        for child in children {
            if child.intersects(&window.content_mask().bounds) {
                let combined = bounds
                    .get()
                    .map_or(child, |previous| previous.union(&child));
                bounds.set(Some(combined));
            }
        }
    })
}

pub(crate) fn frame(rctx: &mut RenderCtx<'_, '_>, id: &str, count: usize) -> Option<Fold> {
    if rctx.cx.reduce_motion() {
        return None;
    }
    let fold = rctx.app.exits.handoffs.advance(id, count, Instant::now())?;
    rctx.window.request_animation_frame();
    Some(fold)
}

pub(crate) struct Fold {
    pub turn: f32,
    space: Pixels,
    outgoing: f32,
    incoming: f32,
}

fn smooth(t: f32) -> f32 {
    let t = t.clamp(0., 1.);
    t * t * (3. - 2. * t)
}

impl Fold {
    fn sample(t: f32, height: Option<Pixels>) -> Self {
        let remaining = (1. - t).powi(3) * (1. + 3. * t);
        let extra = height.map_or(px(0.), |h| (h - px(24.)).max(px(0.)));
        let delay = if height.is_some() { 0.16 } else { 0. };
        Self {
            space: extra * remaining,
            outgoing: if height.is_some() {
                1. - smooth(t / 0.32)
            } else {
                0.
            },
            incoming: smooth((t - delay) / 0.55),
            turn: 1. - smooth((t - 0.21) / 0.79),
        }
    }

    pub(crate) fn render(
        self,
        header: AnyElement,
        children: &[UiNode],
        path: &str,
        rctx: &mut RenderCtx<'_, '_>,
    ) -> AnyElement {
        let mut stack = div().relative().w_full().overflow_hidden().pb(self.space);
        if self.outgoing > 0. {
            let rows = v_flex()
                .absolute()
                .w_full()
                .top(px((self.outgoing - 1.) * 5.))
                .gap_1p5()
                .opacity(self.outgoing)
                .children(render_children(rctx, children, path, "fold"));
            stack = stack
                .child(rows)
                .child(div().absolute().inset_0().block_mouse_except_scroll());
        }
        stack
            .child(
                div()
                    .relative()
                    .w_full()
                    .top(px((1. - self.incoming) * 5.))
                    .opacity(self.incoming)
                    .child(header),
            )
            .into_any_element()
    }
}


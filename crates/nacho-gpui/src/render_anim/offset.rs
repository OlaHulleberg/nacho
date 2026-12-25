use std::cell::Cell;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, Bounds, Element, ElementId, Entity, GlobalElementId, InspectorElementId,
    IntoElement, LayoutId, Pixels, Point, SharedString, Window, point, px,
};
use nacho_contracts::ui::{NodeStyle, UiNode};

use crate::ui_renderer::RenderCtx;

type Position = Point<Pixels>;

#[derive(Clone, Copy)]
struct Motion {
    painted: Position,
    destination: Position,
    start: Position,
    since: Instant,
}

impl Motion {
    fn at(destination: Position, now: Instant) -> Self {
        Self {
            painted: destination,
            destination,
            start: destination,
            since: now,
        }
    }

    fn advance(
        &mut self,
        destination: Position,
        duration: Duration,
        now: Instant,
        armed: bool,
    ) -> Position {
        if duration.is_zero() {
            *self = Self::at(destination, now);
        } else if self.destination != destination {
            if armed || self.painted != self.destination {
                self.start = self.painted;
                self.since = now;
                self.destination = destination;
            } else {
                *self = Self::at(destination, now);
            }
        }
        if self.start == destination {
            return Position::default();
        }
        let t = (now.saturating_duration_since(self.since).as_secs_f32() / duration.as_secs_f32())
            .min(1.);
        let remaining = (1. - t).powi(3) * (1. + 1.6 * t);
        let offset = (self.start - destination) * remaining;
        self.painted = destination + offset;
        offset
    }
}

enum Translation {
    Fixed(Position),
    Column {
        state: Entity<Cell<Option<Motion>>>,
        measure: Pixels,
        duration: Duration,
    },
    Layout {
        state: Entity<Cell<Option<Motion>>>,
        duration: Duration,
        armed: bool,
        bottom_anchor: bool,
    },
}

struct Offset {
    child: AnyElement,
    translation: Translation,
}

pub(super) fn translate(child: AnyElement, offset: Position) -> AnyElement {
    if offset == Position::default() {
        return child;
    }
    Offset {
        child,
        translation: Translation::Fixed(offset),
    }
    .into_any_element()
}

pub fn transition(
    child: AnyElement,
    style: &NodeStyle,
    children: &[UiNode],
    rctx: &mut RenderCtx<'_, '_>,
) -> AnyElement {
    let (Some(key), Some(spec)) = (&style.key, &style.layout_transition) else {
        return child;
    };
    let state = rctx.window.use_keyed_state(
        SharedString::from(format!("position-{key}")),
        rctx.cx,
        |_, _| Cell::new(None),
    );
    let armed = spec
        .on_action
        .as_ref()
        .is_none_or(|action| Some(action) == rctx.app.frame_action.as_ref());
    let duration = layout_duration(rctx, spec.duration_ms);
    let column = match children.last() {
        Some(UiNode::Box { style, .. }) if spec.on_action.is_some() && style.center_x => {
            Some(style)
        }
        _ => None,
    };
    let child = if let Some(inner) = column {
        column_transition(
            child,
            key,
            inner.max_width,
            style.padding_x.unwrap_or_default(),
            rctx,
        )
    } else {
        child
    };
    Offset {
        child,
        translation: Translation::Layout {
            state,
            duration,
            armed,
            bottom_anchor: column.is_some(),
        },
    }
    .into_any_element()
}

fn layout_duration(rctx: &RenderCtx<'_, '_>, ms: u32) -> Duration {
    if rctx.app.width_drag.is_some() {
        Duration::ZERO
    } else {
        Duration::from_millis(u64::from(ms))
    }
}

pub fn column_transition(
    child: AnyElement,
    key: &str,
    max_width: Option<u16>,
    padding: u16,
    rctx: &mut RenderCtx<'_, '_>,
) -> AnyElement {
    let state = rctx.window.use_keyed_state(
        SharedString::from(format!("column-{key}")),
        rctx.cx,
        |_, _| Cell::new(None),
    );
    let measure = px(f32::from(max_width.unwrap_or(u16::MAX)) + 2. * f32::from(padding));
    Offset {
        child,
        translation: Translation::Column {
            state,
            measure,
            duration: layout_duration(rctx, 210),
        },
    }
    .into_any_element()
}

impl Translation {
    fn offset(&self, bounds: Bounds<Pixels>, window: &mut Window, cx: &App) -> Position {
        let mut origin = bounds.origin - window.element_offset();
        let (state, duration, armed) = match self {
            Translation::Fixed(offset) => return *offset,
            Translation::Column {
                state,
                measure,
                duration,
            } => {
                let inset = (bounds.size.width - *measure).max(px(0.)) * 0.5;
                origin = point(origin.x + inset, px(0.));
                (state, *duration, true)
            }
            Translation::Layout {
                state,
                duration,
                armed,
                bottom_anchor,
            } => {
                if *bottom_anchor {
                    origin = point(px(0.), origin.y + bounds.size.height);
                }
                (state, *duration, *armed)
            }
        };
        let now = Instant::now();
        let cell = state.read(cx);
        let mut motion = cell.get().unwrap_or_else(|| Motion::at(origin, now));
        let duration = if cx.reduce_motion() {
            Duration::ZERO
        } else {
            duration
        };
        let offset = motion.advance(origin, duration, now, armed);
        cell.set(Some(motion));
        if offset != Position::default() {
            window.request_animation_frame();
        }
        offset
    }
}

impl Element for Offset {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let offset = self.translation.offset(bounds, window, cx);
        window.with_element_offset(offset, |window| self.child.prepaint(window, cx));
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);
    }
}

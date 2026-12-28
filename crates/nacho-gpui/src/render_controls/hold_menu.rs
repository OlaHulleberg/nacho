use super::{buttons::dispatch_circle_action, dropdown_menu_shell, render_ui_icon};
use crate::{
    app::NachoApp,
    layers::dropdown_priority,
    theme::NachoPalette,
    ui_renderer::{RenderCtx, tone_fg},
};
use gpui::{
    Anchor, Bounds, Context, DispatchPhase, Div, FontWeight, InteractiveElement as _, IntoElement,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement as _, Pixels, Point,
    SharedString, Stateful, StatefulInteractiveElement as _, Styled as _, TouchDragEvent,
    TouchPhase, Window, anchored, canvas, deferred, div, point, px,
};
use gpui_component::{h_flex, v_flex};
use nacho_contracts::ui::{DropdownItem, MenuDivider, UiActionReq};
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

const DELAY: Duration = Duration::from_millis(335);
type Position = Point<Pixels>;
type Button = Stateful<Div>;
type Cx<'a> = Context<'a, NachoApp>;

#[derive(Default, Clone, Copy, PartialEq)]
enum Phase {
    #[default]
    Idle,
    Charging(Position, Instant),
    Drag(Instant),
    Latched(Instant),
    Closing(Instant),
    Cancelled,
}

#[derive(Default)]
pub(crate) struct Hold {
    id: String,
    target: Option<Rc<Target>>,
    phase: Phase,
    rows: Rc<RefCell<Vec<Bounds<Pixels>>>>,
    hot: Option<usize>,
    pub(crate) mounted: bool,
}

impl Hold {
    pub(super) fn charging(&self, id: &str) -> bool {
        self.id == id && matches!(self.phase, Phase::Charging(..))
    }

    pub(crate) fn active(&self) -> bool {
        !matches!(self.phase, Phase::Idle | Phase::Cancelled)
    }

    pub(crate) fn consumed(&self, id: &str) -> bool {
        self.id == id && !matches!(self.phase, Phase::Idle | Phase::Charging(..))
    }

    pub(crate) fn dismiss(&mut self, cx: &mut Cx) -> bool {
        if !self.active() || matches!(self.phase, Phase::Closing(_)) {
            return false;
        }
        self.phase = if cx.reduce_motion() || matches!(self.phase, Phase::Charging(..)) {
            Phase::Cancelled
        } else {
            Phase::Closing(cx.background_executor().now())
        };
        cx.notify();
        true
    }

    fn track(&mut self, pos: Position, cx: &mut Cx) {
        match self.phase {
            Phase::Charging(origin, _) => {
                let d = pos - origin;
                if f32::from(d.x).hypot(f32::from(d.y)) > 10. {
                    self.dismiss(cx);
                }
            }
            Phase::Drag(_) => {
                let hot = self.rows.borrow().iter().position(|b| b.contains(&pos));
                if hot != self.hot {
                    self.hot = hot;
                    cx.notify();
                }
            }
            _ => {}
        }
    }
}

struct Target {
    req: UiActionReq,
    fields: Vec<String>,
    local: Vec<String>,
    items: Vec<DropdownItem>,
}

impl Target {
    fn begin(self: &Rc<Self>, app: &mut NachoApp, pos: Option<Position>, cx: &mut Cx) {
        if pos.is_some()
            && app.menus.hold.id == self.req.surface_id
            && matches!(app.menus.hold.phase, Phase::Latched(_))
        {
            app.menus.hold.dismiss(cx);
            return;
        }
        app.close_context_menu(cx);
        if app.dropdown.id.is_some() {
            app.close_dropdown(cx);
        }
        let now = cx.background_executor().now();
        let phase = pos.map_or(Phase::Latched(now), |p| Phase::Charging(p, now));
        app.menus.hold = Hold {
            id: self.req.surface_id.clone(),
            target: Some(self.clone()),
            phase,
            ..Default::default()
        };
        cx.notify();
        if pos.is_none() {
            return;
        }
        let timer = cx.background_executor().timer(DELAY);
        let owner = Rc::downgrade(self);
        cx.spawn(async move |this, cx| {
            timer.await;
            let _ = this.update(cx, |app, cx| {
                if app.menus.hold.phase == phase && owner.upgrade().is_some() {
                    app.menus.hold.phase = Phase::Drag(cx.background_executor().now());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn choose(&self, app: &mut NachoApp, index: usize, window: &mut Window, cx: &mut Cx) {
        if app.menus.hold.id != self.req.surface_id || !app.menus.hold.dismiss(cx) {
            return;
        }
        let Some(item) = self.items.get(index).filter(|item| !item.disabled) else {
            return;
        };
        let req = UiActionReq {
            surface_id: self.req.surface_id.clone(),
            service: item.service.clone(),
            plugin_id: item.plugin_id.clone(),
            action_id: item.action_id.clone(),
            payload: item.payload.clone(),
        };
        dispatch_circle_action(app, req, (&self.fields, false), window, cx);
    }

    fn release(
        &self,
        app: &mut NachoApp,
        (pos, inside, touch): (Position, bool, bool),
        window: &mut Window,
        cx: &mut Cx,
    ) {
        if app.menus.hold.id != self.req.surface_id {
            return;
        }
        app.menus.hold.track(pos, cx);
        match app.menus.hold.phase {
            Phase::Charging(..) => {
                app.menus.hold.phase = Phase::Idle;
                if touch && inside {
                    dispatch_circle_action(
                        app,
                        self.req.clone(),
                        (&self.fields, false),
                        window,
                        cx,
                    );
                }
            }
            Phase::Drag(start) => {
                if let Some(index) = app.menus.hold.hot {
                    self.choose(app, index, window, cx);
                } else if inside {
                    app.menus.hold.phase = Phase::Latched(start);
                } else {
                    app.menus.hold.dismiss(cx);
                }
            }
            _ => return,
        }
        cx.notify();
    }
}

pub(super) fn exiting(rctx: &mut RenderCtx<'_, '_>, el: Button, id: &str) -> Button {
    let hold = &mut rctx.app.menus.hold;
    if hold.id == id
        && matches!(hold.phase, Phase::Closing(_))
        && let Some(target) = hold.target.clone()
    {
        hold.mounted = true;
        return paint(rctx, el, target);
    }
    el
}

pub(super) fn bind(
    rctx: &mut RenderCtx<'_, '_>,
    el: Button,
    req: &UiActionReq,
    fields: &[String],
    items: &[DropdownItem],
) -> Button {
    if items.is_empty() {
        return el;
    }
    let local = rctx.app.local_fields(fields);
    let hold = &mut rctx.app.menus.hold;
    let target = if hold.id == req.surface_id
        && let Some(target) = hold.target.clone()
    {
        if target.local != local || target.items != items || target.req.payload != req.payload {
            *hold = Hold {
                id: req.surface_id.clone(),
                phase: Phase::Cancelled,
                ..Default::default()
            };
            return el;
        }
        target
    } else {
        Rc::new(Target {
            req: req.clone(),
            fields: fields.to_vec(),
            items: items.to_vec(),
            local,
        })
    };
    let left = target.clone();
    let right = target.clone();
    let el = el
        .relative()
        .on_mouse_down(
            MouseButton::Left,
            rctx.cx
                .listener(move |app, e: &gpui::MouseDownEvent, window, cx| {
                    window.prevent_default();
                    left.begin(app, Some(e.position), cx);
                }),
        )
        .on_mouse_down(
            MouseButton::Right,
            rctx.cx.listener(move |app, _, window, cx| {
                window.prevent_default();
                right.begin(app, None, cx);
            }),
        )
        .child(tracker(target.clone(), rctx.cx));
    if rctx.app.menus.hold.id != req.surface_id {
        return el;
    }
    rctx.app.menus.hold.mounted = true;
    paint(rctx, el, target)
}

fn tracker(target: Rc<Target>, cx: &Cx) -> impl IntoElement {
    let view = cx.weak_entity();
    canvas(
        |bounds, window, _| window.insert_hitbox(bounds, Default::default()),
        move |bounds, hit, window, _| {
            let mouse = view.clone();
            let base = target.clone();
            window.on_mouse_event(move |e: &MouseUpEvent, phase, window, cx| {
                if phase == DispatchPhase::Capture && e.button == MouseButton::Left {
                    let _ = mouse.update(cx, |app, cx| {
                        base.release(
                            app,
                            (e.position, bounds.contains(&e.position), false),
                            window,
                            cx,
                        )
                    });
                }
            });
            let moving = view.clone();
            let id = target.req.surface_id.clone();
            window.on_mouse_event(move |e: &MouseMoveEvent, phase, _, cx| {
                if phase == DispatchPhase::Capture {
                    let _ = moving.update(cx, |app, cx| {
                        if app.menus.hold.id == id {
                            app.menus.hold.track(e.position, cx);
                        }
                    });
                }
            });
            let view = view.clone();
            let target = target.clone();
            window.on_mouse_event(move |e: &TouchDragEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble || !hit.is_hovered_at(e.start_position, window) {
                    return;
                }
                let _ = view.update(cx, |app, cx| match e.phase {
                    TouchPhase::Started => {
                        window.prevent_default();
                        target.begin(app, Some(e.position), cx);
                    }
                    TouchPhase::Moved => app.menus.hold.track(e.position, cx),
                    TouchPhase::Ended => target.release(
                        app,
                        (e.position, bounds.contains(&e.position), true),
                        window,
                        cx,
                    ),
                    TouchPhase::Cancelled => {
                        app.menus.hold.dismiss(cx);
                    }
                });
            });
        },
    )
    .absolute()
    .inset_0()
}

fn spring(ms: f32) -> f32 {
    if ms >= 265. {
        return 1.;
    }
    1. - (-ms / 55.).exp() * ((ms / 43.).cos() + 0.78 * (ms / 43.).sin())
}

fn paint(rctx: &mut RenderCtx<'_, '_>, el: Button, target: Rc<Target>) -> Button {
    let reduced = rctx.cx.reduce_motion();
    let now = rctx.cx.background_executor().now();
    let phase = rctx.app.menus.hold.phase;
    let (ms, progress, alpha) = match phase {
        Phase::Charging(_, start) if !reduced => {
            let t = (now - start).as_secs_f32() / DELAY.as_secs_f32();
            rctx.window.request_animation_frame();
            return el.child(
                div()
                    .absolute()
                    .inset(px(-2. - 3. * t))
                    .rounded_full()
                    .border_2()
                    .border_color(rctx.palette.accent.opacity(t.min(1.))),
            );
        }
        Phase::Drag(start) | Phase::Latched(start) => {
            let ms = if reduced {
                265.
            } else {
                (now - start).as_secs_f32() * 1000.
            };
            if ms < 265. {
                rctx.window.request_animation_frame();
            }
            (ms, spring(ms), (ms / 90.).min(1.))
        }
        Phase::Closing(start) => {
            let t = (now - start).as_secs_f32() / 0.12;
            if reduced || t >= 1. {
                rctx.app.menus.hold.phase = Phase::Cancelled;
                return el;
            }
            rctx.window.request_animation_frame();
            (265., 1. - 0.45 * t, 1. - t)
        }
        _ => return el,
    };
    popup(rctx, el, target, (ms, progress, alpha))
}

fn popup(
    rctx: &mut RenderCtx<'_, '_>,
    el: Button,
    target: Rc<Target>,
    (ms, progress, alpha): (f32, f32, f32),
) -> Button {
    let rows = rctx.app.menus.hold.rows.clone();
    let scale = 0.86 + 0.14 * progress;
    let menu = dropdown_menu_shell("hold-options".into(), rctx.palette, Some(258. * scale))
        .p(px(5.))
        .opacity(alpha)
        .top(px(14. * (1. - progress)))
        .on_mouse_down(MouseButton::Left, |_, w, _| w.prevent_default())
        .on_mouse_down_out(rctx.cx.listener(|app, ev: &MouseDownEvent, _, cx| {
            if !matches!(ev.button, MouseButton::Navigate(_)) {
                app.menus.hold.dismiss(cx);
            }
        }));
    let mut list = v_flex()
        .w_full()
        .on_children_prepainted(move |children, _, _| *rows.borrow_mut() = children.to_vec());
    for (i, item) in target.items.iter().enumerate() {
        let delay = ((target.items.len() - 1 - i).min(6) * 16) as f32;
        let lift = ((ms - delay) / 125.).clamp(0., 1.);
        let action = target.clone();
        list = list.child(
            row(
                item,
                rctx.palette,
                scale,
                rctx.app.menus.hold.hot == Some(i),
            )
            .opacity(lift)
            .top(px(7. * (1. - lift)))
            .on_click(
                rctx.cx
                    .listener(move |app, _, window, cx| action.choose(app, i, window, cx)),
            ),
        );
    }
    let popup = anchored()
        .anchor(Anchor::BottomRight)
        .offset(point(px(0.), px(-8.)))
        .snap_to_window_with_margin(rctx.viewport().popup_margin())
        .child(menu.child(list));
    el.child(
        div()
            .absolute()
            .right_0()
            .top_0()
            .size(px(0.))
            .child(deferred(popup).with_priority(dropdown_priority(rctx.layer_base))),
    )
}

fn row(item: &DropdownItem, p: NachoPalette, scale: f32, hot: bool) -> Button {
    let fg = tone_fg(item.tone, p);
    let mut row = h_flex()
        .id(SharedString::from(format!("hold-{}", item.id)))
        .w_full()
        .h(px(51. * scale))
        .gap(px(12.))
        .px(px(12.))
        .rounded(px(10.))
        .items_center()
        .text_color(fg);
    if item.divider == MenuDivider::Before {
        row = row.mt(px(9.)).child(
            div()
                .absolute()
                .top(px(-5.))
                .left(px(9.))
                .right(px(9.))
                .h(px(1.))
                .bg(p.border),
        );
    }
    if let Some(icon) = &item.icon {
        row = row.child(render_ui_icon(icon, 17. * scale, fg));
    }
    let mut labels = v_flex().flex_1().min_w_0().line_height(px(18.)).child(
        div()
            .font_weight(FontWeight::SEMIBOLD)
            .text_size(px(13.))
            .truncate()
            .child(item.label.clone()),
    );
    if let Some(sub) = &item.subtitle {
        labels = labels.child(
            div()
                .text_size(px(12.))
                .text_color(p.muted)
                .truncate()
                .child(sub.clone()),
        );
    }
    row = row.child(labels);
    if item.active {
        row = row.child(render_ui_icon("check", 15., fg));
    }
    if item.disabled {
        return row.opacity(0.45);
    }
    let fill = p.accent.opacity(0.18);
    if hot {
        row = row.bg(fill);
    }
    row.cursor_pointer().hover(move |s| s.bg(fill))
}

#[cfg(test)]
impl Hold {
    pub(crate) fn bounds(&self) -> Vec<Bounds<Pixels>> {
        self.rows.borrow().clone()
    }
}

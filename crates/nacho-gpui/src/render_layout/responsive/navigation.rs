use std::time::{Duration, Instant};

use gpui::{
    AnyElement, BoxShadow, Div, FontWeight, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, Role, SharedString, StatefulInteractiveElement as _, Styled as _, div,
    linear_color_stop, linear_gradient, px,
};
use gpui_component::{h_flex, v_flex};

use super::{Pane, RAIL_WIDTH, Viewport};
use crate::render_controls::render_ui_icon;
use crate::render_layout::surface_bg_color;
use crate::theme::{NachoPalette, parse_hex_color};
use crate::ui_renderer::RenderCtx;

const GLIDE: Duration = Duration::from_millis(175);

#[derive(Clone, Copy, PartialEq)]
struct Layout {
    viewport: Viewport,
    count: usize,
}

impl Layout {
    fn rail(self) -> bool {
        self.viewport.rail(self.count)
    }

    fn inset(self) -> f32 {
        if self.viewport.short() { 3. } else { 5. }
    }

    fn width(self) -> f32 {
        if self.rail() {
            return RAIL_WIDTH - 8. - 2. * self.inset();
        }
        let available = self.viewport.width - 24. - 2. * self.inset();
        (available / self.count as f32).clamp(48., 105.)
    }

    fn height(self) -> f32 {
        if self.rail() {
            return ((self.viewport.height - 16.) / self.count as f32).clamp(48., 58.);
        }
        if self.viewport.short() { 48. } else { 54. }
    }

    fn slot(self, element: Div) -> Div {
        element
            .w(px(self.width()))
            .h(px(self.height()))
            .flex_shrink_0()
            .rounded_full()
    }
}

#[derive(Default)]
pub(super) struct Indicator(Option<Slide>);

struct Slide {
    layout: Layout,
    target: usize,
    from: f32,
    since: Instant,
}

impl Slide {
    fn position(&self, now: Instant) -> f32 {
        let elapsed = now.saturating_duration_since(self.since);
        if elapsed >= GLIDE {
            return self.target as f32;
        }
        let progress = crate::render_anim::ease_out(elapsed.as_secs_f32() / GLIDE.as_secs_f32());
        self.from + (self.target as f32 - self.from) * progress
    }
}

impl Indicator {
    fn frame(&mut self, layout: Layout, target: usize, now: Instant, reduced: bool) -> f32 {
        let previous = self.0.as_ref().filter(|s| !reduced && s.layout == layout);
        let position = previous.map_or(target as f32, |slide| slide.position(now));
        if previous.is_none_or(|s| s.target != target) {
            self.0 = Some(Slide {
                layout,
                target,
                from: position,
                since: now,
            });
        }
        position
    }
}

pub(crate) fn with_navigation(
    rctx: &mut RenderCtx<'_, '_>,
    content: AnyElement,
    panes: &[Pane<'_>],
) -> AnyElement {
    let layout = Layout {
        viewport: rctx.viewport(),
        count: panes.len(),
    };
    let state = &mut rctx.app.pane_state;
    if layout.count < 2 {
        state.indicator = Indicator::default();
        return content;
    }
    let index = panes
        .iter()
        .position(|p| Some(p.key) == state.selected())
        .unwrap_or(0);
    let position = state
        .indicator
        .frame(layout, index, Instant::now(), rctx.cx.reduce_motion());
    if position != index as f32 {
        rctx.window.request_animation_frame();
    }
    let bg = backdrop(panes[index], rctx.palette);
    let tabs = if layout.rail() { v_flex() } else { h_flex() };
    let tabs = tabs
        .relative()
        .flex_shrink_0()
        .child(highlight(layout, position, rctx.palette))
        .children(panes.iter().map(|p| tab(rctx, *p, layout)));
    let dock = tray(layout, tabs, rctx.palette);
    let body = div().flex_1().min_w_0().min_h_0().child(content);
    if layout.rail() {
        let rail = v_flex()
            .bg(bg)
            .w(px(RAIL_WIDTH))
            .h_full()
            .flex_shrink_0()
            .pt(px(6.))
            .items_center()
            .child(dock);
        h_flex()
            .size_full()
            .child(rail)
            .child(body.h_full())
            .into_any_element()
    } else {
        let short = layout.viewport.short();
        let bottom = h_flex()
            .bg(bg)
            .w_full()
            .flex_shrink_0()
            .justify_center()
            .pt(px(if short { 2. } else { 5. }))
            .pb(px(if short { 4. } else { 11. }))
            .child(dock);
        v_flex()
            .size_full()
            .child(body.w_full())
            .child(bottom)
            .into_any_element()
    }
}

fn backdrop(pane: Pane<'_>, palette: NachoPalette) -> Hsla {
    pane.style
        .colors
        .as_ref()
        .and_then(|c| c.bg.as_deref())
        .and_then(parse_hex_color)
        .or_else(|| {
            pane.style
                .bg
                .and_then(|kind| surface_bg_color(kind, palette))
        })
        .unwrap_or(palette.canvas)
}

fn tray(layout: Layout, tabs: Div, p: NachoPalette) -> AnyElement {
    let dark = p.canvas.l < 0.5;
    let shadow = gpui::black().alpha(if dark { 0.24 } else { 0.09 });
    let inner = layout.width()
        * if layout.rail() {
            1.
        } else {
            layout.count as f32
        };
    let max = (layout.viewport.width - 24. - 2. * layout.inset()).max(1.);
    let tabs = if inner > max {
        div()
            .id("pane-overflow")
            .w(px(max))
            .overflow_x_scroll()
            .child(tabs)
            .into_any_element()
    } else {
        tabs.into_any_element()
    };
    div()
        .id("pane-dock")
        .role(Role::TabList)
        .flex_shrink_0()
        .rounded_full()
        .border_1()
        .border_color(p.floating_edge)
        .bg(p.card.blend(p.text.alpha(if dark { 0.026 } else { 0. })))
        .shadow(vec![
            BoxShadow::new(px(0.), px(4.), shadow)
                .blur_radius(px(14.))
                .spread_radius(px(-2.)),
            BoxShadow::new(px(0.), px(1.), shadow.opacity(0.45)).blur_radius(px(3.)),
        ])
        .p(px(layout.inset() - 1.))
        .child(tabs)
        .into_any_element()
}

fn highlight(layout: Layout, position: f32, p: NachoPalette) -> Div {
    let dark = p.canvas.l < 0.5;
    let mut glow = layout.slot(div()).absolute();
    if layout.rail() {
        glow = glow.top(px(layout.height() * position));
    } else {
        glow = glow.left(px(layout.width() * position));
    }
    glow.bg(linear_gradient(
        177.,
        linear_color_stop(p.accent.alpha(if dark { 0.26 } else { 0.14 }), 0.),
        linear_color_stop(p.accent.alpha(if dark { 0.12 } else { 0.068 }), 1.),
    ))
    .border_1()
    .border_color(p.accent.alpha(if dark { 0.13 } else { 0.105 }))
    .shadow(vec![
        BoxShadow::new(px(0.), px(1.), p.accent.alpha(0.074))
            .blur_radius(px(4.))
            .inset(),
    ])
}

fn tab(rctx: &RenderCtx<'_, '_>, pane: Pane<'_>, layout: Layout) -> AnyElement {
    let p = rctx.palette;
    let active = rctx.app.pane_state.selected() == Some(pane.key);
    let key = pane.key.to_owned();
    let short = layout.viewport.short();
    let label = div()
        .min_w_0()
        .max_w_full()
        .truncate()
        .text_size(px(12.))
        .line_height(px(15.))
        .text_color(if active { p.text } else { p.muted })
        .font_weight(if active {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::MEDIUM
        })
        .child(pane.hint.label.clone());
    let mut tab = layout
        .slot(v_flex())
        .gap(px(if short { 1. } else { 2. }))
        .id(SharedString::from(format!("pane-tab-{key}")))
        .focusable()
        .tab_stop(true)
        .role(Role::Tab)
        .aria_label(pane.hint.label.clone())
        .aria_selected(active)
        .items_center()
        .justify_center()
        .cursor_pointer()
        .focus_visible(move |s| s.shadow(vec![p.ring()]));
    if !active {
        tab = tab
            .hover(move |s| s.bg(p.hover))
            .active(move |s| s.bg(p.pressed));
    }
    tab.child(render_ui_icon(
        &pane.hint.icon,
        if short { 20. } else { 22. },
        if active { p.accent } else { p.muted },
    ))
    .child(label)
    .on_click(rctx.cx.listener(move |app, _, _, cx| {
        app.pane_state.active = Some(key.clone());
        cx.notify();
    }))
    .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(width: f32, height: f32, count: usize) -> Layout {
        Layout {
            viewport: Viewport {
                width,
                height,
                ..Default::default()
            },
            count,
        }
    }

    #[test]
    fn indicator_eases_retargets_without_jumping_and_settles() {
        let layout = layout(360., 720., 3);
        let mut indicator = Indicator::default();
        let now = Instant::now();
        assert_eq!(indicator.frame(layout, 1, now, false), 1.);
        assert_eq!(indicator.frame(layout, 2, now, false), 1.);
        let mid = now + GLIDE / 2;
        let partial = indicator.frame(layout, 2, mid, false);
        assert!(partial > 1.5 && partial < 2.);
        assert_eq!(indicator.frame(layout, 0, mid, false), partial);
        let back = indicator.frame(layout, 0, mid + GLIDE / 2, false);
        assert!(back > 0. && back < partial);
        assert_eq!(indicator.frame(layout, 0, mid + GLIDE, false), 0.);
        assert_eq!(indicator.frame(layout, 0, mid + GLIDE * 2, false), 0.);
    }

    #[test]
    fn dock_snaps_on_resize_keyboard_reflow_or_reduced_motion() {
        let mut indicator = Indicator::default();
        let now = Instant::now();
        let mut index = 0;
        for next in [
            layout(320., 640., 2),
            layout(320., 640., 3),
            layout(320., 374., 3),
            layout(720., 320., 3),
            layout(430., 880., 4),
        ] {
            assert!(next.width() >= 48. && next.height() >= 48.);
            assert_eq!(indicator.frame(next, index, now, false), index as f32);
            assert_eq!(indicator.frame(next, 1 - index, now, false), index as f32);
            index = 1 - index;
        }
        assert_eq!(indicator.frame(layout(430., 880., 4), 3, now, true), 3.);
    }
}

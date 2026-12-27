use std::time::Instant;

use gpui::{
    AnyElement, InteractiveElement as _, IntoElement, ParentElement as _, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, div, px,
};
use gpui_component::{h_flex, v_flex};
use nacho_contracts::ui::{CompactPlacement, UiActionTarget};

use super::Pane;
use crate::layers::DRAWER_BASE;
use crate::render_controls::render_ui_icon;
use crate::ui_renderer::{RenderCtx, render_node};

pub(crate) fn render_drawer(
    rctx: &mut RenderCtx<'_, '_>,
    panes: &[Pane<'_>],
) -> Option<AnyElement> {
    let state = &mut rctx.app.pane_state;
    state.primary.as_ref()?;
    let width = state.drawer_width();
    let (offset, extra, animating) =
        state
            .drawer
            .frame(Instant::now(), width, rctx.cx.reduce_motion());
    if animating {
        rctx.window.request_animation_frame();
    } else if !state.drawer.dragging() && !state.drawer_selected() {
        return None;
    }
    let pane = panes.iter().find(|pane| {
        pane.hint.placement == Some(CompactPlacement::Drawer)
            && (!state.drawer_selected() || state.selected() == Some(pane.key))
    })?;
    let mounted = state.drawer.mounted;
    let id = format!("pane-drawer-{}", pane.key);
    let mut drawer = div().absolute().inset_0();
    let layer = mounted.then(|| drawer_layer(rctx, &id));
    if let Some(layer) = &layer {
        drawer = drawer
            .track_focus(&layer.scope)
            .child(layer.boundary(false));
    }
    let panel = panel(rctx, pane, &id, width);
    let panel = crate::render_anim::translate(
        panel,
        gpui::point(
            rctx.window.pixel_snap(px((offset - 1.) * width + extra)),
            px(0.),
        ),
    );
    if extra > 0. {
        drawer = drawer.child(
            div()
                .absolute()
                .left_0()
                .top_0()
                .bottom_0()
                .w(px(28.))
                .bg(rctx.palette.panel),
        );
    }
    let drawer = drawer
        .child(panel)
        .child(scrim(rctx, pane, width * offset + extra, offset))
        .children(layer.map(|l| l.boundary(true)));
    Some(
        gpui::deferred(drawer)
            .with_priority(DRAWER_BASE)
            .into_any_element(),
    )
}

fn drawer_layer(rctx: &mut RenderCtx<'_, '_>, id: &str) -> crate::app::focus::Layer {
    let target = UiActionTarget {
        service: "client.pane".into(),
        action_id: "close".into(),
        plugin_id: String::new(),
        payload: Default::default(),
    };
    let (layer, fresh) = rctx
        .app
        .layers
        .mount(id, Some(&target), rctx.window, rctx.cx);
    if fresh {
        layer.scope.focus(rctx.window, rctx.cx);
    }
    layer
}

fn panel(rctx: &mut RenderCtx<'_, '_>, pane: &Pane<'_>, id: &str, width: f32) -> AnyElement {
    rctx.app.pane_state.media_width = width;
    let parent = std::mem::replace(&mut rctx.layer_base, DRAWER_BASE);
    let content = render_node(rctx, pane.node, id);
    rctx.layer_base = parent;
    rctx.app.pane_state.media_width = rctx.viewport().width;
    v_flex()
        .absolute()
        .top_0()
        .bottom_0()
        .left_0()
        .w(px(width))
        .overflow_hidden()
        .occlude()
        .bg(rctx.palette.panel)
        .child(content)
        .into_any_element()
}

fn scrim(rctx: &RenderCtx<'_, '_>, pane: &Pane<'_>, left: f32, offset: f32) -> AnyElement {
    div()
        .id("pane-scrim")
        .absolute()
        .top_0()
        .bottom_0()
        .right_0()
        .left(px(left))
        .occlude()
        .bg(gpui::black().alpha(0.42 * offset))
        .focusable()
        .tab_stop(true)
        .role(Role::Button)
        .aria_label(format!("Dismiss {}", pane.hint.label))
        .on_click(rctx.cx.listener(|app, _, window, cx| {
            app.return_to_primary_pane(window, cx);
            cx.stop_propagation();
        }))
        .into_any_element()
}

pub(crate) fn with_navigation(
    rctx: &mut RenderCtx<'_, '_>,
    content: AnyElement,
    panes: &[Pane<'_>],
) -> AnyElement {
    let is_unplaced =
        |p: &Pane<'_>| p.hint.primary_selection.is_none() && p.hint.placement.is_none();
    if panes.len() < 2 || !panes.iter().any(is_unplaced) {
        return content;
    }
    let current = rctx.app.pane_state.selected();
    let primary = rctx.app.pane_state.primary.as_deref();
    let back = current != primary && primary.is_some();
    let choices = panes
        .iter()
        .filter(|p| Some(p.key) != current)
        .filter(|p| {
            if back {
                Some(p.key) == primary
            } else {
                is_unplaced(p)
            }
        })
        .map(|pane| shortcut(rctx, pane, back));
    let bar = h_flex()
        .id("pane-shortcuts")
        .w_full()
        .overflow_x_scroll()
        .on_scroll(rctx.cx.listener(super::NachoApp::reserve_horizontal))
        .flex_shrink_0()
        .bg(rctx.palette.canvas)
        .children(choices);
    v_flex()
        .size_full()
        .child(bar)
        .child(div().flex_1().min_h_0().w_full().child(content))
        .into_any_element()
}

fn shortcut(rctx: &RenderCtx<'_, '_>, pane: &Pane<'_>, back: bool) -> AnyElement {
    let key = pane.key.to_owned();
    let palette = rctx.palette;
    let icon = if back { "arrow-left" } else { &pane.hint.icon };
    h_flex()
        .id(SharedString::from(format!("pane-link-{key}")))
        .focusable()
        .tab_stop(true)
        .role(Role::Button)
        .aria_label(pane.hint.label.clone())
        .cursor_pointer()
        .h(px(44.))
        .px(px(12.))
        .gap(px(8.))
        .flex_shrink_0()
        .text_sm()
        .text_color(palette.text)
        .hover(move |s| s.bg(palette.hover))
        .focus_visible(move |s| s.shadow(vec![palette.ring()]))
        .child(render_ui_icon(icon, 18., palette.muted))
        .child(pane.hint.label.clone())
        .on_click(rctx.cx.listener(move |app, _, _, cx| {
            app.pane_state.open(&key);
            cx.notify();
        }))
        .into_any_element()
}

use std::time::Duration;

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

fn progress(elapsed: Option<Duration>, reduced: bool) -> f32 {
    let Some(elapsed) = elapsed.filter(|_| !reduced) else {
        return 1.;
    };
    crate::render_anim::ease_out((elapsed.as_secs_f32() / 0.18).min(1.))
}

pub(crate) fn render_drawer(
    rctx: &mut RenderCtx<'_, '_>,
    panes: &[Pane<'_>],
) -> Option<AnyElement> {
    let state = &rctx.app.pane_state;
    state.primary.as_ref()?;
    let pane = panes.iter().find(|pane| {
        pane.hint.placement == Some(CompactPlacement::Drawer) && state.selected() == Some(pane.key)
    })?;
    let width = (state.viewport.width * 0.87).min(376.).round();
    let offset = progress(
        state.opened.map(|time| time.elapsed()),
        rctx.cx.reduce_motion(),
    );
    if offset < 1. {
        rctx.window.request_animation_frame();
    }
    let id = format!("pane-drawer-{}", pane.key);
    let target = UiActionTarget {
        service: "client.pane".into(),
        action_id: "close".into(),
        plugin_id: String::new(),
        payload: Default::default(),
    };
    let (layer, fresh) = rctx
        .app
        .layers
        .mount(&id, Some(&target), rctx.window, rctx.cx);
    if fresh {
        layer.scope.focus(rctx.window, rctx.cx);
    }
    rctx.app.pane_state.media_width = width;
    let parent = std::mem::replace(&mut rctx.layer_base, DRAWER_BASE);
    let content = render_node(rctx, pane.node, &id);
    rctx.layer_base = parent;
    rctx.app.pane_state.media_width = rctx.viewport().width;
    let panel = v_flex()
        .absolute()
        .top_0()
        .bottom_0()
        .left_0()
        .w(px(width))
        .overflow_hidden()
        .occlude()
        .bg(rctx.palette.panel)
        .child(content);
    let panel = crate::render_anim::translate(
        panel.into_any_element(),
        gpui::point(rctx.window.pixel_snap(px((offset - 1.) * width)), px(0.)),
    );
    let drawer = div()
        .absolute()
        .inset_0()
        .track_focus(&layer.scope)
        .child(layer.boundary(false))
        .child(panel)
        .child(scrim(rctx, pane, width, offset))
        .child(layer.boundary(true));
    Some(
        gpui::deferred(drawer)
            .with_priority(DRAWER_BASE)
            .into_any_element(),
    )
}

fn scrim(rctx: &RenderCtx<'_, '_>, pane: &Pane<'_>, width: f32, offset: f32) -> AnyElement {
    div()
        .id("pane-scrim")
        .absolute()
        .top_0()
        .bottom_0()
        .right_0()
        .left(px(width * offset))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slide_eases_and_honors_reduced_motion() {
        let mid = Some(Duration::from_millis(90));
        assert_eq!(progress(None, false), 1.);
        assert_eq!(progress(Some(Duration::ZERO), false), 0.);
        assert!((0.5..1.).contains(&progress(mid, false)));
        assert_eq!(progress(mid, true), 1.);
        assert_eq!(progress(Some(Duration::from_secs(3)), false), 1.);
    }
}

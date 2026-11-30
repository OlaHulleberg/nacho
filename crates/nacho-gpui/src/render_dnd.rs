use gpui::{
    AnyElement, AppContext as _, Bounds, Context, Div, DragMoveEvent, Empty, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Point, Render, SharedString,
    Stateful, StatefulInteractiveElement as _, Styled as _, Window, div, px, relative,
};
use nacho_contracts::ui::{Axis, DragSpec, DropSpec, NodeStyle, UiActionReq, UiNode};
use serde_json::{Value, json};

use crate::theme::NachoPalette;
use crate::ui_renderer::{RenderCtx, render_node};

#[derive(Clone)]
pub struct GenericDragData {
    pub channel: String,
    pub payload: Value,
    pub preview_label: String,
}

struct DragPreview {
    label: String,
    palette: NachoPalette,
}

impl Render for DragPreview {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px(px(10.))
            .py(px(5.))
            .rounded(px(8.))
            .bg(self.palette.card)
            .border_1()
            .border_color(self.palette.accent)
            .shadow_lg()
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .text_color(self.palette.text)
            .child(self.label.clone())
    }
}

#[derive(Clone)]
struct SplitDragData {
    id: String,
    axis: Axis,
    min_first_px: u16,
    min_second_px: u16,
}

struct EmptyDragView;

impl Render for EmptyDragView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

pub fn attach_drag_and_drop(
    rctx: &mut RenderCtx<'_, '_>,
    mut el: Stateful<Div>,
    style: &NodeStyle,
    surface_id: &str,
) -> Stateful<Div> {
    if let Some(drag) = style.drag.as_ref() {
        el = attach_drag_source(el, drag, rctx.palette);
    }
    if let Some(drop_spec) = style.drop.as_ref() {
        el = attach_drop_target(rctx, el, drop_spec, surface_id);
    }
    el
}

fn attach_drag_source(el: Stateful<Div>, drag: &DragSpec, palette: NachoPalette) -> Stateful<Div> {
    let preview_label = drag
        .preview_label
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| drag.channel.clone());
    let data = GenericDragData {
        channel: drag.channel.clone(),
        payload: drag.payload.clone(),
        preview_label,
    };
    el.on_drag(data, move |drag_data, _, _, cx| {
        let label = drag_data.preview_label.clone();
        cx.new(|_| DragPreview { label, palette })
    })
}

fn attach_drop_target(
    rctx: &mut RenderCtx<'_, '_>,
    el: Stateful<Div>,
    drop_spec: &DropSpec,
    surface_id: &str,
) -> Stateful<Div> {
    let can_channel = drop_spec.channel.clone();
    let over_channel = drop_spec.channel.clone();
    let drop_channel = drop_spec.channel.clone();
    let accent = rctx.palette.accent;
    let accent_soft = rctx.palette.accent_soft;
    let base_req = UiActionReq {
        surface_id: surface_id.to_owned(),
        plugin_id: drop_spec.plugin_id.clone(),
        service: drop_spec.service.clone(),
        action_id: drop_spec.action_id.clone(),
        payload: drop_spec.payload.clone(),
    };
    el.can_drop(move |any, _, _| {
        any.downcast_ref::<GenericDragData>()
            .is_some_and(|drag| drag.channel == can_channel)
    })
    .drag_over::<GenericDragData>(move |mut style, drag, _, _| {
        if drag.channel == over_channel {
            style.border_color = Some(accent);
            style.background = Some(accent_soft.into());
        }
        style
    })
    .on_drop(
        rctx.cx
            .listener(move |this, drag: &GenericDragData, _, cx| {
                if drag.channel != drop_channel {
                    return;
                }
                let mut req = base_req.clone();
                req.payload = drop_action_payload(&base_req.payload, &drag.payload);
                this.dispatch_ui_action(req, cx);
            }),
    )
}

pub fn drop_action_payload(target: &Value, dragged: &Value) -> Value {
    json!({
        "target": target,
        "dragged": dragged,
    })
}

pub fn render_split_pane(rctx: &mut RenderCtx<'_, '_>, node: &UiNode, path: &str) -> AnyElement {
    let UiNode::SplitPane {
        id,
        axis,
        initial_ratio_pct,
        min_first_px,
        min_second_px,
        first,
        second,
    } = node
    else {
        return div().into_any_element();
    };
    let ratio = rctx
        .app
        .split_ratios
        .get(id)
        .copied()
        .unwrap_or_else(|| initial_ratio_from_pct(*initial_ratio_pct));
    let first_el = render_node(rctx, first, &format!("{path}-sp0"));
    let second_el = render_node(rctx, second, &format!("{path}-sp1"));
    let handle = build_split_handle(
        id,
        *axis,
        *min_first_px,
        *min_second_px,
        rctx.palette,
    );
    let (pane_one, pane_two, container) = build_split_panes(*axis, ratio, first_el, second_el);
    let pane_id = id.clone();
    container
        .id(SharedString::from(format!("split-pane-{id}-{path}")))
        .on_drag_move::<SplitDragData>(rctx.cx.listener(
            move |this, ev: &DragMoveEvent<SplitDragData>, _, cx| {
                let drag = ev.drag(cx);
                if drag.id != pane_id {
                    return;
                }
                let Some(next) = compute_split_ratio(
                    ev.bounds,
                    ev.event.position,
                    drag.axis,
                    drag.min_first_px,
                    drag.min_second_px,
                ) else {
                    return;
                };
                let prev = this.split_ratios.get(&pane_id).copied();
                if prev.is_none_or(|p| (p - next).abs() > 0.0005) {
                    this.split_ratios.insert(pane_id.clone(), next);
                    cx.notify();
                }
            },
        ))
        .child(pane_one)
        .child(handle)
        .child(pane_two)
        .into_any_element()
}

fn build_split_panes(
    axis: Axis,
    ratio: f32,
    first_el: AnyElement,
    second_el: AnyElement,
) -> (Div, Div, Div) {
    match axis {
        Axis::Horizontal => (
            div()
                .flex()
                .flex_col()
                .w(relative(ratio))
                .h_full()
                .min_w_0()
                .min_h_0()
                .overflow_hidden()
                .child(first_el),
            div()
                .flex()
                .flex_col()
                .flex_1()
                .h_full()
                .min_w_0()
                .min_h_0()
                .overflow_hidden()
                .child(second_el),
            div()
                .flex()
                .flex_row()
                .flex_1()
                .size_full()
                .min_w_0()
                .min_h_0()
                .overflow_hidden(),
        ),
        Axis::Vertical => (
            div()
                .flex()
                .flex_col()
                .w_full()
                .h(relative(ratio))
                .min_w_0()
                .min_h_0()
                .overflow_hidden()
                .child(first_el),
            div()
                .flex()
                .flex_col()
                .flex_1()
                .w_full()
                .min_w_0()
                .min_h_0()
                .overflow_hidden()
                .child(second_el),
            div()
                .flex()
                .flex_col()
                .flex_1()
                .size_full()
                .min_w_0()
                .min_h_0()
                .overflow_hidden(),
        ),
    }
}

fn build_split_handle(
    id: &str,
    axis: Axis,
    min_first_px: u16,
    min_second_px: u16,
    palette: NachoPalette,
) -> Stateful<Div> {
    let drag_data = SplitDragData {
        id: id.to_owned(),
        axis,
        min_first_px,
        min_second_px,
    };
    let line = match axis {
        Axis::Horizontal => div().w(px(1.)).h_full().bg(palette.border),
        Axis::Vertical => div().h(px(1.)).w_full().bg(palette.border),
    };
    let base = div()
        .id(SharedString::from(format!("split-handle-{id}")))
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0();
    let sized = match axis {
        Axis::Horizontal => base.w(px(5.)).h_full().cursor_col_resize(),
        Axis::Vertical => base.h(px(5.)).w_full().cursor_row_resize(),
    };
    sized
        .hover(move |s| s.bg(palette.accent_soft))
        .on_drag(drag_data, |_, _, _, cx| cx.new(|_| EmptyDragView))
        .child(line)
}

pub fn initial_ratio_from_pct(pct: u8) -> f32 {
    f32::from(pct.clamp(5, 95)) / 100.0
}

pub fn compute_split_ratio(
    bounds: Bounds<Pixels>,
    position: Point<Pixels>,
    axis: Axis,
    min_first_px: u16,
    min_second_px: u16,
) -> Option<f32> {
    let (origin, total, cursor) = match axis {
        Axis::Horizontal => (
            f32::from(bounds.origin.x),
            f32::from(bounds.size.width),
            f32::from(position.x),
        ),
        Axis::Vertical => (
            f32::from(bounds.origin.y),
            f32::from(bounds.size.height),
            f32::from(position.y),
        ),
    };
    clamp_split_ratio(cursor - origin, total, min_first_px, min_second_px)
}

pub fn clamp_split_ratio(
    offset_px: f32,
    total_px: f32,
    min_first_px: u16,
    min_second_px: u16,
) -> Option<f32> {
    if !total_px.is_finite() || total_px <= 1.0 {
        return None;
    }
    let min_first = f32::from(min_first_px);
    let min_second = f32::from(min_second_px);
    let min_ratio = (min_first / total_px).clamp(0.05, 0.90);
    let max_ratio = (1.0 - (min_second / total_px)).clamp(0.10, 0.95);
    let (lo, hi) = if min_ratio <= max_ratio {
        (min_ratio, max_ratio)
    } else {
        (0.5, 0.5)
    };
    Some((offset_px / total_px).clamp(lo, hi))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_split_ratio_respects_min_px_and_bounds() {
        assert_eq!(clamp_split_ratio(50.0, 1000.0, 200, 250), Some(0.2));
        assert_eq!(clamp_split_ratio(900.0, 1000.0, 200, 250), Some(0.75));
        assert_eq!(clamp_split_ratio(400.0, 1000.0, 200, 250), Some(0.4));
        assert_eq!(clamp_split_ratio(50.0, 0.0, 200, 250), None);
        assert_eq!(clamp_split_ratio(100.0, 300.0, 250, 250), Some(0.5));
    }

    #[test]
    fn drop_payload_combines_target_and_dragged_values() {
        let out = drop_action_payload(&json!({"column": "done"}), &json!({"ticket_id": "INC-42"}));
        assert_eq!(out["target"]["column"], "done");
        assert_eq!(out["dragged"]["ticket_id"], "INC-42");
    }

    #[test]
    fn initial_ratio_clamps_to_safe_bounds() {
        assert_eq!(initial_ratio_from_pct(0), 0.05);
        assert_eq!(initial_ratio_from_pct(35), 0.35);
        assert_eq!(initial_ratio_from_pct(100), 0.95);
    }
}

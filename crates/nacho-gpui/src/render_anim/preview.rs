use std::cell::Cell;
use std::time::Instant;

use gpui::{
    AnyElement, Div, Hsla, IntoElement, ParentElement as _, SharedString, Styled as _, div, px,
};
use nacho_contracts::ui::{
    ActionPreview, AnimationEasing, AnimationKind, AnimationSpec, NodeStyle, UiNode,
};

use super::{Surface, ease_out, reveal_height, reveal_progress};
use crate::ui_renderer::RenderCtx;

#[derive(Clone, Copy)]
struct Fill {
    from: Hsla,
    painted: Hsla,
    target: Hsla,
    since: Instant,
}

impl Fill {
    fn at(color: Hsla, now: Instant) -> Self {
        Self {
            from: color,
            painted: color,
            target: color,
            since: now,
        }
    }

    fn advance(&mut self, target: Hsla, now: Instant, reduced: bool) -> Hsla {
        if reduced {
            *self = Self::at(target, now);
        } else if self.target != target {
            self.from = self.painted;
            self.target = target;
            self.since = now;
        }
        if self.painted != target && now > self.since {
            let t = now.saturating_duration_since(self.since).as_secs_f32() / 0.12;
            self.painted = if t >= 1. {
                target
            } else if target.a == 0. {
                self.from.opacity(1. - ease_out(t))
            } else {
                super::hover_color(self.from, target, ease_out(t))
            };
        }
        self.painted
    }
}

pub(crate) fn control_fill(key: String, target: Hsla, rctx: &mut RenderCtx<'_, '_>) -> Hsla {
    let now = Instant::now();
    let state = rctx.window.use_keyed_state(
        SharedString::from(format!("fill-{key}")),
        rctx.cx,
        |_, _| Cell::new(Fill::at(target, now)),
    );
    let cell = state.read(rctx.cx);
    let mut fill = cell.get();
    let color = fill.advance(target, now, rctx.cx.reduce_motion());
    cell.set(fill);
    if color != target {
        rctx.window.request_animation_frame();
    }
    color
}

pub(crate) fn prepare(source: &UiNode, projected: &mut UiNode) {
    let (UiNode::Box {
        style: original, ..
    }
    | UiNode::Clickable {
        style: original, ..
    }) = source
    else {
        return;
    };
    let UiNode::Box { style, .. } = projected else {
        return;
    };
    match original.action_preview.as_deref() {
        Some(ActionPreview::Navigate { .. })
            if !style.animation.as_ref().is_some_and(|a| a.repeat) => {}
        Some(ActionPreview::Choice { .. } | ActionPreview::Replace { .. })
            if style.animation.is_none() => {}
        _ => return,
    }
    style.animation = Some(AnimationSpec {
        kind: AnimationKind::ScaleIn,
        duration_ms: 160,
        easing: AnimationEasing::EaseOut,
        repeat: false,
        live: false,
    });
}

pub(crate) fn disclosure(
    el: Div,
    style: &NodeStyle,
    rendered: &mut Vec<AnyElement>,
    path: &str,
    rctx: &mut RenderCtx<'_, '_>,
) -> Div {
    if !matches!(
        style.action_preview.as_deref(),
        Some(ActionPreview::Disclosure { .. })
    ) || rctx.virtual_row.is_some()
    {
        return el;
    }
    let open = rendered.len() > 1;
    let progress = reveal_progress(format!("fold-{path}"), Surface::Disclosure, open, rctx);
    let measured = rctx.window.use_keyed_state(
        SharedString::from(format!("fold-size-{path}")),
        rctx.cx,
        |_, _| Cell::new(px(0.)),
    );
    if open && progress < 1. {
        let body = div()
            .flex()
            .flex_col()
            .w_full()
            .gap(px(f32::from(style.gap.unwrap_or_default())))
            .opacity(progress)
            .children(rendered.drain(1..));
        rendered.push(reveal_height(
            body.into_any_element(),
            format!("fold-body-{path}").into(),
            progress,
        ));
    } else if !open && progress > 0. {
        return el.pb(measured.read(rctx.cx).get() * progress);
    } else if open {
        return el.on_children_prepainted(move |bounds, _, cx| {
            if let (Some(first), Some(last)) = (bounds.first(), bounds.last()) {
                measured.read(cx).set(last.bottom() - first.bottom());
            }
        });
    }
    el
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn selection_retargets_from_painted_color_and_settles() {
        let now = Instant::now();
        let start = gpui::transparent_black();
        let end = gpui::white();
        let mut fill = Fill::at(start, now);
        assert_eq!(fill.advance(start, now, false), start);
        assert_eq!(fill.advance(end, now, false), start);
        let half = now + Duration::from_millis(60);
        let mid = fill.advance(end, half, false);
        assert!((mid.a - 0.875).abs() < 0.001);
        assert_eq!(fill.advance(start, half, false), mid);
        assert_eq!(
            fill.advance(start, half + Duration::from_millis(121), false),
            start
        );
        assert_eq!(
            fill.advance(end, half + Duration::from_millis(130), true),
            end
        );
    }
}

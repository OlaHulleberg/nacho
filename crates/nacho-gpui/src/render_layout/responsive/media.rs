use std::borrow::Cow;

use nacho_contracts::ui::{Axis, NodeStyle, UiMediaRule, UiNode};

use super::Viewport;
use crate::render_layout::resize;
use crate::ui_renderer::RenderCtx;

impl Viewport {
    pub(super) fn matches(self, rule: &UiMediaRule) -> bool {
        rule.min_width.is_none_or(|v| self.width >= f32::from(v))
            && rule.max_width.is_none_or(|v| self.width <= f32::from(v))
            && rule.min_height.is_none_or(|v| self.height >= f32::from(v))
            && rule.max_height.is_none_or(|v| self.height <= f32::from(v))
    }

    pub(crate) fn fits(self, node: &UiNode) -> bool {
        let (UiNode::Box { style, .. }
        | UiNode::Scroll { style, .. }
        | UiNode::Clickable { style, .. }) = node
        else {
            return true;
        };
        style
            .min_viewport_height
            .is_none_or(|h| self.height >= f32::from(h))
            && !style
                .media
                .iter()
                .rev()
                .filter(|rule| self.matches(rule))
                .find_map(|rule| rule.hidden)
                .unwrap_or(false)
    }

    pub(crate) fn resolve(self, base: &NodeStyle) -> Cow<'_, NodeStyle> {
        let mut style = Cow::Borrowed(base);
        for rule in base.media.iter().filter(|rule| self.matches(rule)) {
            let out = style.to_mut();
            out.axis = rule.axis.unwrap_or(out.axis);
            out.width = rule.width.or(out.width);
            out.height = rule.height.or(out.height);
            out.max_width = rule.max_width_px.or(out.max_width);
            out.padding_x = rule.padding_x.or(out.padding_x);
            out.padding_y = rule.padding_y.or(out.padding_y);
            out.gap = rule.gap.or(out.gap);
        }
        style
    }
}

impl RenderCtx<'_, '_> {
    fn fixed_pane_width(&self, node: &UiNode) -> Option<f32> {
        let UiNode::Box { style, .. } = node else {
            return None;
        };
        style.compact_pane.as_ref()?;
        let style = self.media_viewport().resolve(style);
        let width = resize::width(self, &style).or(style.width)?;
        Some(f32::from(width.min(style.max_width.unwrap_or(width))))
    }

    pub(crate) fn remaining_width(&self, style: &NodeStyle, children: &[UiNode]) -> Option<f32> {
        if self.viewport().single_pane() || style.axis != Axis::Horizontal {
            return None;
        }
        let viewport = self.media_viewport();
        let mut remaining = viewport.width;
        for child in children {
            if let Some(width) = self.fixed_pane_width(child)
                && viewport.fits(child)
            {
                remaining -= width + f32::from(style.gap.unwrap_or_default());
            }
        }
        (remaining < viewport.width)
            .then(|| (remaining - 2. * f32::from(style.padding_x.unwrap_or_default())).max(0.))
    }

    pub(crate) fn render_in_pane(
        &mut self,
        node: &UiNode,
        path: &str,
        remaining: Option<f32>,
    ) -> gpui::AnyElement {
        let parent = self.media_viewport().width;
        let width = match (node, remaining) {
            (UiNode::Overlay { .. }, _) => self.viewport().width,
            (_, Some(space)) => self.fixed_pane_width(node).unwrap_or(space),
            _ => parent,
        };
        self.app.pane_state.media_width = width;
        let rendered = crate::ui_renderer::render_node(self, node, path);
        self.app.pane_state.media_width = parent;
        rendered
    }
}

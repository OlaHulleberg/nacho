#[cfg(test)]
mod tests;

use gpui::{Div, Styled as _, WindowButtonLayout, px};
use nacho_contracts::ui::{Axis, NodeStyle, UiNode, WindowRegion};

pub(crate) struct Titlebar<'a> {
    pub(super) layout: WindowButtonLayout,
    pub(super) height: u16,
    pub(super) regions: Vec<Region<'a>>,
}

pub(super) struct Region<'a> {
    style: &'a NodeStyle,
    width: Option<u16>,
    left: u16,
    right: u16,
}

impl Default for Titlebar<'_> {
    fn default() -> Self {
        Self {
            layout: super::EMPTY,
            height: 46,
            regions: Vec::new(),
        }
    }
}

impl<'a> Titlebar<'a> {
    pub(super) fn arrange(
        root: &'a UiNode,
        layout: WindowButtonLayout,
        left: u16,
        right: u16,
    ) -> Self {
        let mut bar = Self {
            layout,
            ..Self::default()
        };
        if !bar.collect(root, None) {
            bar.regions.clear();
            return bar;
        }
        let mut remaining = left;
        for region in &mut bar.regions {
            region.left = remaining;
            remaining = remaining.saturating_sub(region.width.unwrap_or(u16::MAX));
        }
        remaining = right;
        for region in bar.regions.iter_mut().rev() {
            region.right = remaining;
            remaining = remaining.saturating_sub(region.width.unwrap_or(u16::MAX));
        }
        bar
    }

    fn collect(&mut self, node: &'a UiNode, width: Option<u16>) -> bool {
        let (axis, children, width) = match node {
            UiNode::Box { style, children } if style.window_region == WindowRegion::Drag => {
                self.height = style.height.unwrap_or(self.height);
                self.regions.push(Region {
                    style,
                    width: style.width.or(width),
                    left: 0,
                    right: 0,
                });
                return children.iter().any(has_controls);
            }
            UiNode::Box { style, children } => (style.axis, children, style.width.or(width)),
            UiNode::Column { children, .. } => (Axis::Vertical, children, width),
            UiNode::Row { children, .. } => (Axis::Horizontal, children, width),
            _ => return false,
        };
        let mut found = false;
        for child in children {
            if matches!(child, UiNode::Overlay { .. }) {
                continue;
            }
            found |= self.collect(child, width);
            if axis == Axis::Vertical {
                break;
            }
        }
        found
    }

    pub fn inline(&self) -> bool {
        self.regions.is_empty() && self.layout != super::EMPTY
    }

    pub fn inset(&self, el: Div, style: &NodeStyle) -> Div {
        let Some(region) = self.regions.iter().find(|r| std::ptr::eq(r.style, style)) else {
            return el;
        };
        let inset = region.left + region.right;
        if inset == 0 {
            return el;
        }
        if region
            .width
            .is_some_and(|width| width < inset.saturating_add(self.height))
        {
            return el.mt(px(f32::from(self.height)));
        }
        let padding = f32::from(style.padding_x.unwrap_or_default());
        el.pl(px(f32::from(region.left) + padding))
            .pr(px(f32::from(region.right) + padding))
            .overflow_hidden()
    }
}

fn has_controls(node: &UiNode) -> bool {
    match node {
        UiNode::WindowControls => true,
        UiNode::Box { children, .. }
        | UiNode::Row { children, .. }
        | UiNode::Column { children, .. } => children.iter().any(has_controls),
        _ => false,
    }
}

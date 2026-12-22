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
    pane: Option<&'a NodeStyle>,
    left: u16,
    right: u16,
}

impl Region<'_> {
    fn width(&self) -> Option<u16> {
        self.style.width.or_else(|| self.pane?.width)
    }

    fn inset_target(&self, height: u16) -> (&NodeStyle, bool) {
        let inset = self.left.saturating_add(self.right);
        let below = inset > 0
            && self
                .width()
                .is_some_and(|w| w < inset.saturating_add(height));
        if below
            && let Some(pane) = self
                .pane
                .filter(|p| p.full_height && p.width == self.width())
        {
            return (pane, true);
        }
        (self.style, below)
    }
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
            remaining = remaining.saturating_sub(region.width().unwrap_or(u16::MAX));
        }
        remaining = right;
        for region in bar.regions.iter_mut().rev() {
            region.right = remaining;
            remaining = remaining.saturating_sub(region.width().unwrap_or(u16::MAX));
        }
        bar
    }

    fn collect(&mut self, node: &'a UiNode, pane: Option<&'a NodeStyle>) -> bool {
        let (axis, children, pane) = match node {
            UiNode::Box { style, children } if style.window_region == WindowRegion::Drag => {
                self.height = style.height.unwrap_or(self.height);
                self.regions.push(Region {
                    style,
                    pane,
                    left: 0,
                    right: 0,
                });
                return children.iter().any(has_controls);
            }
            UiNode::Box { style, children } => {
                let pane = style.width.map(|_| style).or(pane);
                (style.axis, children, pane)
            }
            UiNode::Column { children, .. } => (Axis::Vertical, children, pane),
            UiNode::Row { children, .. } => (Axis::Horizontal, children, pane),
            _ => return false,
        };
        let mut found = false;
        for child in children {
            if matches!(child, UiNode::Overlay { .. }) {
                continue;
            }
            found |= self.collect(child, pane);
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
        if style.window_region != WindowRegion::Drag && !style.full_height {
            return el;
        }
        let Some((region, below)) = self.regions.iter().find_map(|region| {
            let (target, below) = region.inset_target(self.height);
            std::ptr::eq(target, style).then_some((region, below))
        }) else {
            return el;
        };
        if below {
            let el = el.mt(px(f32::from(self.height)));
            return if style.full_height {
                el.h_auto().self_stretch()
            } else {
                el
            };
        }
        if region.left == 0 && region.right == 0 {
            return el;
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

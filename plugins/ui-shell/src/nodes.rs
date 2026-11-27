use nacho_contracts::ui::{Axis, NodeStyle, SurfaceBg, UiNode};

pub(crate) fn root(children: Vec<UiNode>) -> UiNode {
    UiNode::Box {
        style: NodeStyle {
            axis: Axis::Horizontal,
            full_height: true,
            bg: Some(SurfaceBg::Canvas),
            ..NodeStyle::default()
        },
        children,
    }
}

pub(crate) fn stage(children: Vec<UiNode>) -> UiNode {
    UiNode::Box {
        style: NodeStyle {
            axis: Axis::Vertical,
            flex_grow: Some(1),
            full_height: true,
            bg: Some(SurfaceBg::Canvas),
            ..NodeStyle::default()
        },
        children,
    }
}

pub(crate) fn slot(name: &str) -> UiNode {
    UiNode::SlotRef {
        slot: name.to_owned(),
    }
}

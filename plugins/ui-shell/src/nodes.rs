use nacho_contracts::ui::{Axis, BorderSide, NodeStyle, SurfaceBg, UiNode};

pub(crate) fn root(children: Vec<UiNode>) -> UiNode {
    UiNode::Box {
        style: NodeStyle {
            axis: Axis::Horizontal,
            full_height: true,
            padding_x: Some(8),
            padding_y: Some(8),
            gap: Some(8),
            bg: Some(SurfaceBg::Panel),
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
            radius: Some(14),
            bg: Some(SurfaceBg::Canvas),
            border: Some(BorderSide::All),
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

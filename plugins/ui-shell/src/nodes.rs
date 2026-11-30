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

pub(crate) fn wrap_nodes(nodes: Vec<UiNode>) -> Option<UiNode> {
    match nodes.len() {
        0 => None,
        1 => nodes.into_iter().next(),
        _ => Some(UiNode::Column {
            gap: 8,
            children: nodes,
        }),
    }
}

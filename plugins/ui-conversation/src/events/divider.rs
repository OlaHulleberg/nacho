use nacho_contracts::ui::{Align, Axis, BorderSide, NodeStyle, TextSize, UiNode, UiTone};

use crate::nodes;

pub(super) fn compaction(kind: &str) -> UiNode {
    let label = match kind {
        "compaction_failed" => "Context compaction failed",
        "compaction_cancelled" => "Context compaction cancelled",
        _ => "Context compacted",
    };
    line(nodes::text(label, TextSize::Xs, UiTone::Muted))
}

pub(super) fn line(center: UiNode) -> UiNode {
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            gap: Some(12),
            padding_y: Some(4),
            animation: Some(nodes::fade_in()),
            ..NodeStyle::default()
        },
        vec![hairline(), center, hairline()],
    )
}

fn hairline() -> UiNode {
    nodes::boxed(
        NodeStyle {
            flex_grow: Some(1),
            height: Some(1),
            border: Some(BorderSide::Top),
            ..NodeStyle::default()
        },
        Vec::new(),
    )
}

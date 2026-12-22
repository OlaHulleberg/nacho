use nacho_contracts::session::SessionEvent;
use nacho_contracts::ui::{NodeStyle, UiNode};

use crate::nodes;

pub(super) fn time(event: &SessionEvent) -> Option<u64> {
    event.payload["timestamp_ms"]
        .as_u64()
        .filter(|ms| (1..=253_402_300_799_999).contains(ms))
}

pub(super) fn group<'a>(
    start: &SessionEvent,
    mut members: impl Iterator<Item = &'a SessionEvent>,
    node: UiNode,
) -> UiNode {
    if members.all(|event| time(event).is_some()) {
        stamp(start, node)
    } else {
        node
    }
}

pub(super) fn stamp(event: &SessionEvent, mut node: UiNode) -> UiNode {
    let Some(ms) = time(event) else {
        return node;
    };
    match &mut node {
        UiNode::Box { style, .. } | UiNode::Clickable { style, .. } => {
            style.hover_timestamp_ms = Some(ms);
            node
        }
        _ => nodes::boxed(
            NodeStyle {
                hover_timestamp_ms: Some(ms),
                ..Default::default()
            },
            vec![node],
        ),
    }
}

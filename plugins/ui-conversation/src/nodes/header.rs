use super::*;
use nacho_contracts::ui::{OverflowMode, UiMediaRule, WindowRegion};

fn horizontal(gap: u16) -> NodeStyle {
    NodeStyle {
        axis: Axis::Horizontal,
        align: Some(Align::Center),
        gap: Some(gap),
        ..Default::default()
    }
}

pub(crate) fn title(value: &str) -> UiNode {
    let mut label = bold(value, TextSize::Sm, UiTone::Default);
    if let UiNode::RichText { truncate, .. } = &mut label {
        *truncate = true;
    }
    label
}

pub(crate) fn detail(children: Vec<UiNode>) -> UiNode {
    boxed(
        NodeStyle {
            media: vec![UiMediaRule {
                max_width: Some(599),
                hidden: Some(true),
                ..Default::default()
            }],
            ..horizontal(6)
        },
        children,
    )
}

pub(crate) fn identity(key: Option<String>, children: Vec<UiNode>) -> UiNode {
    boxed(
        NodeStyle {
            animation: key.as_ref().map(|_| fade_in()),
            key,
            flex_grow: Some(1),
            overflow: Some(OverflowMode::Hidden),
            ..horizontal(8)
        },
        children,
    )
}

pub(crate) fn bar(identity: UiNode, actions: Vec<UiNode>) -> UiNode {
    let tools = boxed(
        NodeStyle {
            media: vec![UiMediaRule {
                max_width: Some(599),
                gap: Some(2),
                max_width_px: Some(148),
                ..Default::default()
            }],
            overflow: Some(OverflowMode::ScrollX),
            ..horizontal(8)
        },
        actions,
    );
    boxed(
        NodeStyle {
            height: Some(46),
            padding_x: Some(18),
            justify: Some(Justify::Between),
            window_region: WindowRegion::Drag,
            media: vec![
                UiMediaRule {
                    max_width: Some(599),
                    padding_x: Some(10),
                    gap: Some(4),
                    ..Default::default()
                },
                UiMediaRule {
                    max_height: Some(479),
                    height: Some(40),
                    ..Default::default()
                },
            ],
            ..horizontal(8)
        },
        vec![identity, tools],
    )
}

use nacho_contracts::ui::{Align, Axis, NodeStyle, TextSize, UiNode, UiTone};

use super::clock::Clock;
use crate::cache::{CachedChatFrame, LivePhase};
use crate::events::{ToolActivity, subagents};
use crate::nodes;

fn active(frame: &CachedChatFrame) -> bool {
    frame.live.phase == LivePhase::Running
        && frame.history.tool_activity != ToolActivity::WaitingForInput
}

pub(super) fn clock(frame: &CachedChatFrame) -> Option<Clock> {
    if !active(frame) {
        return None;
    }
    Some(Clock::new(
        frame.session_id.as_deref()?,
        frame.history.started_ms?,
    ))
}

pub(super) fn thinking(frame: &CachedChatFrame) -> Option<UiNode> {
    if frame.live.phase != LivePhase::Running || frame.history.tool_activity != ToolActivity::None {
        return None;
    }
    let detail = frame.live.detail.as_deref()?.trim();
    let label = match detail.trim_end_matches(['.', '…']) {
        "Thinking" | "Reasoning" => "Thinking...",
        _ => detail.strip_prefix("Thinking: ")?.trim(),
    };
    Some(UiNode::Spinner {
        label: Some(label.to_owned()),
        size: None,
    })
}

pub(super) fn row(frame: &CachedChatFrame) -> Option<UiNode> {
    active(frame).then(|| indicator(clock(frame)))
}

pub(super) fn starting() -> UiNode {
    indicator(None)
}

fn indicator(clock: Option<Clock>) -> UiNode {
    let label = clock.map_or_else(
        || nodes::text("Working…", TextSize::Sm, UiTone::Muted),
        |clock| clock.label(subagents::now_ms()),
    );
    let row = nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            height: Some(22),
            ..Default::default()
        },
        vec![label],
    );
    nodes::boxed(
        NodeStyle {
            key: Some("conversation-activity".into()),
            padding_x: Some(24),
            ..Default::default()
        },
        vec![nodes::centered(782, 0, vec![row])],
    )
}

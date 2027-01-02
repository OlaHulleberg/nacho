use nacho_contracts::session::SessionEvent;
use nacho_contracts::ui::{LabelHandoff, NodeStyle, UiNode, UiTone};

use super::{timestamps, tool_icons, tools};

pub(super) fn terminal(turn: &[SessionEvent]) -> Option<&SessionEvent> {
    for event in turn.iter().rev() {
        match event.kind.as_str() {
            "assistant_message" | "cancelled" | "empty_response" | "error" => return Some(event),
            "tool_call" | "reasoning_summary" => return None,
            _ => {}
        }
    }
    None
}

pub(super) fn summary(event: &SessionEvent) -> Option<UiNode> {
    let field = if event.kind == "reasoning_summary" {
        "content"
    } else {
        "reasoning_summary"
    };
    let text = event.payload[field].as_str()?.trim();
    if text.is_empty() {
        return None;
    }
    let id = format!("thought-{}-{}", event.session_id, event.seq);
    let body = UiNode::Scroll {
        id: format!("{id}-scroll"),
        style: NodeStyle {
            max_height: Some(384),
            padding_y: Some(0),
            ..Default::default()
        },
        mode: Default::default(),
        on_near_start: None,
        on_near_end: None,
        children: vec![UiNode::Markdown {
            id: format!("{id}-text"),
            content: text.to_owned(),
            stream_smooth: false,
        }],
    };
    Some(UiNode::Collapsible {
        id,
        title: thought_preview(text),
        icon: Some(tool_icons::THOUGHT.svg()),
        subtitle: None,
        trailing: None,
        tone: UiTone::Muted,
        default_open: false,
        live: false,
        children: vec![body],
    })
}

fn thought_preview(text: &str) -> String {
    let source: String = text.chars().take(512).collect();
    let plain = source
        .lines()
        .next()
        .unwrap_or_default()
        .trim_start_matches(['#', '>', ' '])
        .replace("**", "")
        .replace('`', "")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if plain.is_empty() {
        return "Thought".to_owned();
    }
    tools::compact_snippet(&plain, 160)
}

pub(super) fn failure(payload: &serde_json::Value) -> (&'static str, UiTone) {
    let title = match payload["stop"]["reason"].as_str() {
        Some("interrupted") => "Turn interrupted",
        Some("max_tokens") => "Response truncated at the token limit",
        Some("max_turn_requests") => "Turn limit reached",
        Some("max_budget") => "Budget limit reached",
        Some("context_limit") => "Context limit reached",
        Some("rate_limit") => "Rate limit reached",
        Some("refusal") => "Agent declined to continue",
        Some("skipped") => "Turn skipped",
        Some("deferred") => "Turn deferred",
        Some("hook_stopped") => "Turn stopped by a hook",
        Some("structured_output_limit") => "Structured output retry limit reached",
        _ => return ("Request failed", UiTone::Danger),
    };
    (title, UiTone::Warning)
}

pub(super) enum TurnItem<'a> {
    Step {
        event: &'a SessionEvent,
        node: UiNode,
    },
    Pinned {
        event: &'a SessionEvent,
        node: UiNode,
    },
}

impl TurnItem<'_> {
    pub(super) fn into_node(self) -> UiNode {
        match self {
            Self::Step { node, .. } | Self::Pinned { node, .. } => node,
        }
    }

    fn node(&self) -> &UiNode {
        match self {
            Self::Step { node, .. } | Self::Pinned { node, .. } => node,
        }
    }

    fn is_pinned(&self) -> bool {
        matches!(self, Self::Pinned { .. })
    }
}

pub(super) fn unwrap_items(items: Vec<TurnItem<'_>>) -> Vec<UiNode> {
    items.into_iter().map(TurnItem::into_node).collect()
}

pub(super) fn finish(
    items: Vec<TurnItem<'_>>,
    turn: &[SessionEvent],
    end: Option<&SessionEvent>,
    settled: bool,
) -> Vec<UiNode> {
    let Some(start) = turn.first().filter(|e| e.kind == "user_message") else {
        return unwrap_items(items);
    };
    if items.is_empty() {
        return Vec::new();
    }
    let base_id = format!("turn-work-{}-{}", start.session_id, start.seq);
    if !settled {
        return mark_unsettled(items, &base_id);
    }
    let has_active = items
        .iter()
        .any(|item| !item.is_pinned() && super::has_active_tool(std::slice::from_ref(item.node())));
    let Some(end) = end.filter(|_| !has_active) else {
        return unwrap_items(items);
    };
    if !items.iter().any(TurnItem::is_pinned) {
        return vec![collapse_whole_turn(items, turn, start, end, base_id)];
    }
    collapse_segments(items, start, end, &base_id)
}

fn segment_id(base_id: &str, segment: usize) -> String {
    if segment == 0 {
        base_id.to_owned()
    } else {
        format!("{base_id}-{segment}")
    }
}

fn mark_unsettled(items: Vec<TurnItem<'_>>, base_id: &str) -> Vec<UiNode> {
    let mut out = Vec::with_capacity(items.len());
    let mut segment = 0_usize;
    let mut step_index = 0_usize;
    let mut in_steps = false;
    for item in items {
        match item {
            TurnItem::Step { mut node, .. } => {
                let id = segment_id(base_id, segment);
                mark_step(&mut node, &id, step_index);
                step_index += 1;
                in_steps = true;
                out.push(node);
            }
            TurnItem::Pinned { node, .. } => {
                if in_steps {
                    segment += 1;
                    step_index = 0;
                    in_steps = false;
                }
                out.push(node);
            }
        }
    }
    out
}

fn mark_step(node: &mut UiNode, id: &str, index: usize) {
    let marker = Some(Box::new(LabelHandoff {
        target_id: id.to_owned(),
        duration_ms: 260,
    }));
    if let UiNode::Box { style, .. } = node {
        style.key.get_or_insert_with(|| format!("{id}-step-{index}"));
        style.label_handoff = marker;
    } else {
        let style = NodeStyle {
            key: Some(format!("{id}-step-{index}")),
            label_handoff: marker,
            ..Default::default()
        };
        *node = crate::nodes::boxed(style, vec![node.clone()]);
    }
}

fn collapse_whole_turn(
    items: Vec<TurnItem<'_>>,
    turn: &[SessionEvent],
    start: &SessionEvent,
    end: &SessionEvent,
    id: String,
) -> UiNode {
    let work = UiNode::Collapsible {
        id,
        title: elapsed(start, end).map_or_else(
            || "Worked".into(),
            |ms| format!("Worked for {}", duration(ms)),
        ),
        subtitle: None,
        trailing: None,
        icon: None,
        tone: UiTone::Muted,
        default_open: false,
        live: false,
        children: unwrap_items(items),
    };
    let activity = turn.iter().filter(|e| {
        matches!(
            e.kind.as_str(),
            "tool_call" | "reasoning_summary" | "assistant_message" | "agent_activity"
        )
    });
    timestamps::group(start, activity, work)
}

fn collapse_segments(
    items: Vec<TurnItem<'_>>,
    start: &SessionEvent,
    end: &SessionEvent,
    base_id: &str,
) -> Vec<UiNode> {
    let mut out = Vec::new();
    let mut steps: Vec<(&SessionEvent, UiNode)> = Vec::new();
    let mut segment = 0_usize;
    let mut first_segment = true;
    for item in items {
        match item {
            TurnItem::Step { event, node } => steps.push((event, node)),
            TurnItem::Pinned { event, node } => {
                if !steps.is_empty() {
                    let seg_start = if first_segment { start } else { steps[0].0 };
                    let id = segment_id(base_id, segment);
                    out.push(collapse_segment(
                        std::mem::take(&mut steps),
                        seg_start,
                        event,
                        id,
                    ));
                    segment += 1;
                }
                first_segment = false;
                out.push(node);
            }
        }
    }
    if !steps.is_empty() {
        let seg_start = if first_segment { start } else { steps[0].0 };
        let id = segment_id(base_id, segment);
        out.push(collapse_segment(steps, seg_start, end, id));
    }
    out
}

fn collapse_segment(
    steps: Vec<(&SessionEvent, UiNode)>,
    seg_start: &SessionEvent,
    seg_end: &SessionEvent,
    id: String,
) -> UiNode {
    let all_timed = steps.iter().all(|(event, _)| timestamps::time(event).is_some());
    let children = steps.into_iter().map(|(_, node)| node).collect();
    let work = UiNode::Collapsible {
        id,
        title: elapsed(seg_start, seg_end).map_or_else(
            || "Worked".into(),
            |ms| format!("Worked for {}", duration(ms)),
        ),
        subtitle: None,
        trailing: None,
        icon: None,
        tone: UiTone::Muted,
        default_open: false,
        live: false,
        children,
    };
    if all_timed {
        timestamps::stamp(seg_start, work)
    } else {
        work
    }
}

fn elapsed(start: &SessionEvent, end: &SessionEvent) -> Option<u64> {
    timestamps::time(end)?.checked_sub(timestamps::time(start)?)
}

fn duration(ms: u64) -> String {
    if ms < 1000 {
        return format!("{}ms", ms.max(1));
    }
    if ms < 10_000 {
        let tenths = (ms + 50) / 100;
        return format!("{}s", tenths as f64 / 10.0);
    }
    let total = ms / 1000;
    match (total / 3600, total / 60 % 60, total % 60) {
        (0, 0, s) => format!("{s}s"),
        (0, m, s) => format!("{m}m {s}s"),
        (h, 0, 0) => format!("{h}h"),
        (h, 0, s) => format!("{h}h {s}s"),
        (h, m, s) => format!("{h}h {m}m {s}s"),
    }
}

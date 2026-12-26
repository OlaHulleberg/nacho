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

pub(super) fn finish(
    items: &mut Vec<UiNode>,
    turn: &[SessionEvent],
    end: Option<&SessionEvent>,
    reply_at: Option<usize>,
    settled: bool,
) {
    let Some(start) = turn.first().filter(|e| e.kind == "user_message") else {
        return;
    };
    let count = end.and(reply_at).unwrap_or(items.len());
    if count == 0 {
        return;
    }
    let id = format!("turn-work-{}-{}", start.session_id, start.seq);
    if !settled {
        mark_steps(&mut items[..count], &id);
        return;
    }
    let Some(end) = end.filter(|_| !super::has_active_tool(items)) else {
        return;
    };
    let Some(at) = reply_at.filter(|at| *at > 0 && *at < items.len()) else {
        return;
    };
    let reply = items.split_off(at);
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
        children: std::mem::take(items),
    };
    let activity = turn.iter().filter(|e| {
        matches!(
            e.kind.as_str(),
            "tool_call" | "reasoning_summary" | "assistant_message" | "agent_activity"
        )
    });
    items.push(timestamps::group(start, activity, work));
    items.extend(reply);
}

fn mark_steps(steps: &mut [UiNode], id: &str) {
    for (index, node) in steps.iter_mut().enumerate() {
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

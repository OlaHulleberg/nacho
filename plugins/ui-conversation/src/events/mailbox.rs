use nacho_contracts::agent::AgentSource;
use nacho_contracts::session::SessionEvent;
use nacho_contracts::ui::{Axis, Justify, NodeStyle, TextSize, UiNode, UiTone};
use serde::Deserialize;
use serde_json::Value;

use super::{content, tool_icons};
use crate::nodes;

pub(crate) fn is_wakeup(event: &SessionEvent) -> bool {
    if event.kind != "user_message" {
        return false;
    }
    let payload = &event.payload;
    if payload["channel_notice"].is_object() {
        return true;
    }
    if payload.get("source").and_then(Value::as_str) == Some("mailbox_wakeup") {
        return true;
    }
    payload.get("automation").is_none()
        && ["images", "audio", "attachments"].iter().all(|key| {
            payload
                .get(*key)
                .is_none_or(|v| v.as_array().is_some_and(Vec::is_empty))
        })
        && parse_unread_count(&content(payload)).is_some()
}

fn parse_unread_count(text: &str) -> Option<&str> {
    let summary = text
        .strip_prefix("You have ")?
        .strip_suffix(" in your mailbox. Use read_mailbox when ready.")?;
    let (count, noun) = summary.split_once(" unread ")?;
    if count.is_empty() || count.starts_with('0') || !count.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let expected = if count == "1" { "message" } else { "messages" };
    (noun == expected).then_some(summary)
}

fn subtitle(payload: &Value, text: &str) -> Option<String> {
    let sender = AgentSource::deserialize(&payload["agent"])
        .ok()
        .map(|agent| {
            let name = agent
                .title
                .filter(|title| !title.trim().is_empty())
                .unwrap_or(agent.session_id);
            name.split_whitespace().collect::<Vec<_>>().join(" ")
        })
        .filter(|name| !name.is_empty());
    let label = match (sender, parse_unread_count(text)) {
        (Some(name), Some(count)) => format!("{name} · {count}"),
        (Some(name), None) => name,
        (None, count) => count?.to_owned(),
    };
    Some(label.chars().take(80).collect())
}

pub(super) fn render(event: &SessionEvent) -> UiNode {
    let text = content(&event.payload);
    let id = format!("mailbox-wake-{}-{}", event.session_id, event.seq);
    if let Ok(n) = nacho_contracts::channels::ChannelNoticeSource::deserialize(
        &event.payload["channel_notice"],
    ) {
        let sender = n.sender_label.or(n.sender_id).unwrap_or_default();
        let title = if n.kind == nacho_contracts::channels::ChannelKind::Direct {
            "Direct message"
        } else {
            "Channel message"
        };
        return UiNode::Collapsible {
            title: title.into(),
            subtitle: Some(format!(
                "{sender} · {} · {} unread",
                n.title, n.unread_count
            )),
            trailing: None,
            icon: Some(tool_icons::MAIL.svg()),
            tone: UiTone::Muted,
            default_open: true,
            live: false,
            children: vec![
                nodes::Action::new(&format!("{id}-open"), "service.ui.channels", "focus")
                    .plugin_id("nacho.ui.channels")
                    .label("Open channel")
                    .payload(serde_json::json!({"channel_id":n.channel_id}))
                    .build(),
            ],
            id,
        };
    }
    historical(event, id, text)
}
fn historical(event: &SessionEvent, id: String, text: String) -> UiNode {
    let fold = UiNode::Collapsible {
        title: "Mailbox wakeup".into(),
        subtitle: subtitle(&event.payload, &text),
        trailing: None,
        icon: Some(tool_icons::MAIL.svg()),
        tone: UiTone::Muted,
        default_open: false,
        live: false,
        children: vec![UiNode::SelectableText {
            id: format!("{id}-text"),
            value: text,
            size: TextSize::Sm,
            tone: UiTone::Muted,
        }],
        id,
    };
    let reminder = nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            max_width: Some(560),
            ..NodeStyle::default()
        },
        vec![fold],
    );
    nodes::boxed(
        NodeStyle {
            key: Some(format!("mailbox-wake-{}", event.seq)),
            axis: Axis::Horizontal,
            justify: Some(Justify::End),
            animation: Some(nodes::fade_in()),
            ..NodeStyle::default()
        },
        vec![reminder],
    )
}

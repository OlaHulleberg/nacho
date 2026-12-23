mod blocks;
mod tools;
#[cfg(target_os = "android")]
mod view;

#[cfg(target_os = "android")]
pub use view::render;

use blocks::{Block, preview};
use nacho_contracts::session::SessionEvent;
use serde_json::Value;

#[derive(Debug, PartialEq, Eq)]
enum Kind {
    User,
    Assistant,
    Tool,
    Pending,
    Failure,
    Note,
}

#[derive(Debug, PartialEq, Eq)]
struct Row {
    kind: Kind,
    title: String,
    blocks: Vec<Block>,
}

impl Row {
    fn new(kind: Kind, title: impl Into<String>) -> Self {
        Self {
            kind,
            title: title.into(),
            blocks: Vec::new(),
        }
    }

    fn note(&mut self, text: &str) {
        if !text.trim().is_empty() {
            self.blocks.push(Block::Note(preview(text, 384, 4)));
        }
    }
}

fn field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key)?.as_str().filter(|s| !s.trim().is_empty())
}

fn project(events: &[SessionEvent], draft: &str) -> Vec<Row> {
    let mut rows = Vec::new();
    let mut last_reply = None;
    for (event, tool) in events.iter().zip(tools::index(events)) {
        let data = &event.payload;
        let content = field(data, "content");
        match event.kind.as_str() {
            "user_message" => {
                last_reply = None;
                user(&mut rows, data, content.unwrap_or_default());
            }
            "assistant_message" => {
                last_reply = content;
                summary(&mut rows, field(data, "reasoning_summary"));
                if let Some(text) = content {
                    assistant(&mut rows, "Nacho", text);
                }
            }
            "reasoning_summary" => summary(&mut rows, content),
            "tool_call" | "tool_pending" | "tool_result" => {
                if let Some(state) = tool {
                    rows.push(tools::card(data, state));
                }
            }
            "assistant_attachment" => {
                if let Some(name) = field(data, "name") {
                    rows.push(Row::new(
                        Kind::Note,
                        format!("File · {}", preview(name, 200, 1)),
                    ));
                }
            }
            "cancelled" | "empty_response" | "error" => rows.push(status(event, content)),
            "compacted" => rows.push(Row::new(Kind::Note, "Context compacted")),
            _ => {}
        }
    }
    if !draft.trim().is_empty() && last_reply != Some(draft) {
        assistant(&mut rows, "Nacho · Writing…", draft);
    }
    rows
}

fn user(rows: &mut Vec<Row>, data: &Value, text: &str) {
    if data["internal"] == true || data["source"] == "delegated_wakeup" {
        return;
    }
    let author = if data["automation"].is_object() {
        "Automation"
    } else if data["agent"].is_object() {
        "Agent"
    } else if text
        .trim_start()
        .starts_with("[Delegated Subagent Results]")
    {
        return;
    } else {
        "You"
    };
    let mut row = Row::new(Kind::User, author);
    if !text.is_empty() {
        row.blocks.push(Block::Text(preview(text, 32_768, 800)));
    }
    for (key, label) in [
        ("images", "Image"),
        ("audio", "Audio"),
        ("attachments", "File"),
    ] {
        if let Some(files) = data[key].as_array() {
            for file in files.iter().take(8) {
                let name = field(file, "name").unwrap_or("Attachment");
                row.note(&format!("{label} · {}", preview(name, 200, 1)));
            }
        }
    }
    if !row.blocks.is_empty() {
        rows.push(row);
    }
}

fn assistant(rows: &mut Vec<Row>, title: &str, text: &str) {
    let mut row = Row::new(Kind::Assistant, title);
    row.blocks = blocks::message(text);
    if !row.blocks.is_empty() {
        rows.push(row);
    }
}

fn summary(rows: &mut Vec<Row>, text: Option<&str>) {
    if let Some(text) = text {
        let mut row = Row::new(Kind::Note, "Reasoning summary");
        row.note(text);
        rows.push(row);
    }
}

fn status(event: &SessionEvent, content: Option<&str>) -> Row {
    let mut row = match event.kind.as_str() {
        "cancelled" => Row::new(Kind::Note, "Stopped"),
        "empty_response" => Row::new(Kind::Note, "No response"),
        _ => Row::new(Kind::Failure, "Request failed"),
    };
    if let Some(detail) = content.or_else(|| field(&event.payload, "message")) {
        row.note(detail);
    }
    row
}

#[cfg(test)]
mod tests;

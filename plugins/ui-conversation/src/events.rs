use std::collections::BTreeMap;

use nacho_contracts::session::SessionEvent;
use nacho_contracts::ui::{
    Align, Axis, BorderSide, ButtonVariant, Justify, NodeStyle, SurfaceBg, TextSize, UiNode, UiTone,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::manifest::SERVICE;
use crate::nodes::{self, Action};

#[derive(Debug, Clone, Default, Deserialize)]
struct ToolResult {
    #[serde(default)]
    stdout: String,
    #[serde(default)]
    stderr: String,
    #[serde(default)]
    exit_code: i32,
    #[serde(default)]
    backend_used: String,
    #[serde(default)]
    files_modified: Vec<String>,
}

pub(crate) fn build(events: &[SessionEvent], files: &BTreeMap<String, String>) -> Vec<UiNode> {
    let results = collect_results(events);
    let mut nodes: Vec<UiNode> = Vec::new();
    for event in events {
        match event.kind.as_str() {
            "user_message" => nodes.push(user_message(event)),
            "assistant_message" => nodes.push(assistant_message(event)),
            "tool_call" => nodes.push(tool_call(event, &results)),
            "error" => nodes.push(error_note(event)),
            _ => {}
        }
    }
    if !files.is_empty() {
        nodes.push(changed_files(files));
    }
    nodes
}

fn collect_results(events: &[SessionEvent]) -> BTreeMap<String, ToolResult> {
    events
        .iter()
        .filter(|event| event.kind == "tool_result")
        .filter_map(|event| {
            let call_id = event.payload.get("call_id").and_then(Value::as_str)?;
            let result = event.payload.get("result")?;
            let parsed = serde_json::from_value::<ToolResult>(result.clone()).ok()?;
            Some((call_id.to_owned(), parsed))
        })
        .collect()
}

fn content(payload: &Value) -> String {
    payload
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn user_message(event: &SessionEvent) -> UiNode {
    let bubble = nodes::boxed(
        NodeStyle {
            max_width: Some(560),
            padding_x: Some(14),
            padding_y: Some(10),
            radius: Some(14),
            bg: Some(SurfaceBg::UserBubble),
            border: Some(BorderSide::All),
            ..NodeStyle::default()
        },
        vec![nodes::text(
            content(&event.payload),
            TextSize::Sm,
            UiTone::Default,
        )],
    );
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            justify: Some(Justify::End),
            ..NodeStyle::default()
        },
        vec![bubble],
    )
}

fn assistant_message(event: &SessionEvent) -> UiNode {
    let markdown = UiNode::Markdown {
        id: format!("assistant-{}", event.seq),
        content: content(&event.payload),
    };
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            gap: Some(12),
            align: Some(Align::Start),
            ..NodeStyle::default()
        },
        vec![nodes::avatar(22), markdown],
    )
}

fn tool_call(event: &SessionEvent, results: &BTreeMap<String, ToolResult>) -> UiNode {
    let call_id = event
        .payload
        .get("call_id")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let code = event
        .payload
        .get("code")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let language = event
        .payload
        .get("language")
        .and_then(Value::as_str)
        .unwrap_or("nacho-script");
    let result = results.get(call_id);
    let exit = result.map_or(0, |item| item.exit_code);
    let tone = if exit == 0 {
        UiTone::Success
    } else {
        UiTone::Danger
    };
    let mut children = vec![UiNode::Code {
        value: code.to_owned(),
        language: Some(language.to_owned()),
    }];
    if let Some(item) = result {
        children.extend(output(item));
    }
    UiNode::Collapsible {
        id: format!("tool-{call_id}"),
        title: tool_name(event),
        subtitle: result.map(|item| item.backend_used.clone()),
        trailing: Some(format!("exit {exit}")),
        icon: Some(tool_icon(result).to_owned()),
        tone,
        default_open: false,
        children,
    }
}

fn tool_icon(result: Option<&ToolResult>) -> &'static str {
    match result {
        Some(item) if !item.files_modified.is_empty() => "file-code",
        _ => "terminal",
    }
}

fn tool_name(event: &SessionEvent) -> String {
    event
        .payload
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("code_exec")
        .to_owned()
}

fn output(result: &ToolResult) -> Vec<UiNode> {
    let mut children = Vec::new();
    if !result.stdout.is_empty() {
        children.push(UiNode::Code {
            value: result.stdout.clone(),
            language: None,
        });
    }
    if !result.stderr.is_empty() {
        children.push(UiNode::Code {
            value: result.stderr.clone(),
            language: None,
        });
    }
    if !result.files_modified.is_empty() {
        children.push(nodes::text(
            format!("modified: {}", result.files_modified.join(", ")),
            TextSize::Xs,
            UiTone::Muted,
        ));
    }
    children
}

fn error_note(event: &SessionEvent) -> UiNode {
    let settings = Action::new("error-model-settings", "service.ui.shell", "set_view")
        .icon("sliders-horizontal")
        .label("Open Model Settings")
        .variant(ButtonVariant::Secondary)
        .payload(json!({ "view": "settings" }))
        .build();
    UiNode::Card {
        title: Some("error".to_owned()),
        tone: UiTone::Danger,
        children: vec![
            nodes::text(content(&event.payload), TextSize::Sm, UiTone::Danger),
            settings,
        ],
    }
}

fn changed_files(files: &BTreeMap<String, String>) -> UiNode {
    let rows = files
        .iter()
        .map(|(path, body)| file_row(path, body.len()))
        .collect();
    UiNode::Card {
        title: Some("CHANGED FILES".to_owned()),
        tone: UiTone::Default,
        children: rows,
    }
}

fn file_row(path: &str, len: usize) -> UiNode {
    let view = Action::new(&format!("view-{path}"), SERVICE, "open_file")
        .icon("file-code")
        .label("View diff")
        .variant(ButtonVariant::Ghost)
        .payload(json!({ "path": path }))
        .build();
    nodes::justify_row(
        8,
        Justify::Between,
        vec![
            nodes::icon("file-code", 14, UiTone::Muted),
            nodes::text(path, TextSize::Sm, UiTone::Default),
            nodes::text(format!("{len}B"), TextSize::Xs, UiTone::Muted),
            view,
        ],
    )
}

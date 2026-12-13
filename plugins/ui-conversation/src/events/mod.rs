mod model_switch;
mod patch;
mod tools;

use std::collections::BTreeMap;

use nacho_contracts::llm::ImageAttachment;
use nacho_contracts::session::SessionEvent;
use nacho_contracts::ui::{
    Align, Axis, ButtonVariant, Justify, NodeStyle, SurfaceBg, TextSize, UiNode, UiTone,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::manifest::SERVICE;
use crate::nodes::{self, Action};
use crate::providers::ProvidersView;

use self::tools::{arg_str, is_ok, tool_call, tool_name};

#[derive(Debug, Clone, Default, Deserialize)]
pub(super) struct ToolResult {
    #[serde(default)]
    pub(super) ok: Option<bool>,
    #[serde(default)]
    pub(super) summary: String,
    #[serde(default)]
    pub(super) output: String,
    #[serde(default)]
    pub(super) file_path: Option<String>,
    #[serde(default)]
    pub(super) additions: u32,
    #[serde(default)]
    pub(super) deletions: u32,
    #[serde(default)]
    stdout: String,
    #[serde(default)]
    stderr: String,
    #[serde(default)]
    exit_code: Option<i32>,
    #[serde(default)]
    backend_used: String,
    #[serde(default)]
    files_modified: Vec<String>,
}

pub(crate) fn build(
    events: &[SessionEvent],
    files: &BTreeMap<String, usize>,
    providers: &ProvidersView,
) -> Vec<UiNode> {
    let results = collect_results(events);
    let mut seen_calls = std::collections::HashSet::<String>::new();
    let mut nodes: Vec<UiNode> = Vec::new();
    let mut turn_items: Vec<UiNode> = Vec::new();
    let mut pending_tools: Vec<&SessionEvent> = Vec::new();
    let mut last_model: Option<model_switch::TurnModelMeta> = None;
    for (idx, event) in events.iter().enumerate() {
        if event.kind == "tool_call" {
            let call_id = event
                .payload
                .get("call_id")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if call_id.is_empty() || seen_calls.insert(call_id.to_owned()) {
                pending_tools.push(event);
            }
            continue;
        }
        if event.kind == "tool_result" {
            continue;
        }
        flush_tool_run(&mut pending_tools, &results, &mut turn_items);
        match event.kind.as_str() {
            "user_message" => {
                flush_assistant_turn(&mut turn_items, &mut nodes);
                if let Some(current) = model_switch::extract(event) {
                    if let Some(prev) = &last_model
                        && prev != &current
                    {
                        nodes.push(model_switch::render_switch(prev, &current, providers));
                    }
                    last_model = Some(current);
                }
                nodes.push(user_message(event));
            }
            "assistant_message" => {
                let show_actions = !next_in_same_turn(&events[idx + 1..]);
                turn_items.push(assistant_message(event, show_actions));
            }
            "cancelled" => turn_items.push(cancelled_note()),
            "empty_response" => turn_items.push(empty_response_note(event)),
            "error" => turn_items.push(error_note(event)),
            _ => {}
        }
    }
    flush_tool_run(&mut pending_tools, &results, &mut turn_items);
    flush_assistant_turn(&mut turn_items, &mut nodes);
    if !files.is_empty() {
        nodes.push(changed_files(files));
    }
    nodes
}

fn next_in_same_turn(rest: &[SessionEvent]) -> bool {
    for event in rest {
        match event.kind.as_str() {
            "tool_result" => continue,
            "user_message" => return false,
            "tool_call" | "assistant_message" | "cancelled" | "empty_response" | "error" => {
                return true;
            }
            _ => continue,
        }
    }
    false
}

fn flush_assistant_turn(turn_items: &mut Vec<UiNode>, out: &mut Vec<UiNode>) {
    if turn_items.is_empty() {
        return;
    }
    let items = std::mem::take(turn_items);
    out.push(nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(6),
            ..NodeStyle::default()
        },
        items,
    ));
}

fn flush_tool_run(
    pending: &mut Vec<&SessionEvent>,
    results: &BTreeMap<String, ToolResult>,
    out: &mut Vec<UiNode>,
) {
    if pending.is_empty() {
        return;
    }
    let batch = std::mem::take(pending);
    let mut rows = Vec::new();
    let mut idx = 0;
    while idx < batch.len() {
        if is_file_rw(batch[idx]) {
            let start = idx;
            while idx < batch.len() && is_file_rw(batch[idx]) {
                idx += 1;
            }
            let slice = &batch[start..idx];
            if slice.len() > 1 {
                rows.push(file_rw_group(slice, results));
            } else {
                rows.push(tool_call(slice[0], results));
            }
        } else {
            rows.push(tool_call(batch[idx], results));
            idx += 1;
        }
    }
    rows.extend(batch.iter().filter_map(|event| patch::preview(event, results)));
    let first_seq = batch.first().map_or(0, |event| event.seq);
    out.push(nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(6),
            key: Some(format!("tool-run-{first_seq}")),
            hover_group: Some(format!("tool-run-{first_seq}")),
            animation: Some(nodes::slide_up()),
            ..NodeStyle::default()
        },
        rows,
    ));
}

fn is_file_rw(event: &SessionEvent) -> bool {
    matches!(
        tool_name(event).as_str(),
        "read_file" | "write_file" | "edit_file"
    )
}

#[derive(Default)]
struct RwGroupStats {
    reads: usize,
    writes: usize,
    adds: u32,
    dels: u32,
    running: bool,
    failed: bool,
    names: Vec<String>,
}

impl RwGroupStats {
    fn collect(group: &[&SessionEvent], results: &BTreeMap<String, ToolResult>) -> Self {
        let mut stats = Self::default();
        for event in group {
            stats.record(event, results);
        }
        stats
    }

    fn record(&mut self, event: &SessionEvent, results: &BTreeMap<String, ToolResult>) {
        if tool_name(event) == "read_file" {
            self.reads += 1;
        } else {
            self.writes += 1;
        }
        let result = results.get(event_call_id(event));
        match result {
            None => self.running = true,
            Some(item) => {
                if !is_ok(item) {
                    self.failed = true;
                }
                self.adds = self.adds.saturating_add(item.additions);
                self.dels = self.dels.saturating_add(item.deletions);
            }
        }
        if let Some(path) = arg_str(event, "path")
            .or_else(|| result.and_then(|item| item.file_path.as_deref()))
        {
            let short = path.rsplit('/').next().unwrap_or(path).to_owned();
            if !self.names.contains(&short) {
                self.names.push(short);
            }
        }
    }
}

fn file_rw_group(group: &[&SessionEvent], results: &BTreeMap<String, ToolResult>) -> UiNode {
    let stats = RwGroupStats::collect(group, results);
    let first_id = group.first().map_or("group", |e| event_call_id(e));
    let children = group.iter().map(|e| tool_call(e, results)).collect();
    let icon = if stats.writes > 0 {
        "file-pen-line"
    } else {
        "eye"
    };
    let subtitle = (!stats.names.is_empty()).then(|| summarize_names(&stats.names));
    let tone = if stats.failed {
        UiTone::Danger
    } else {
        UiTone::Default
    };
    UiNode::Collapsible {
        id: format!("tool-rw-group-{first_id}"),
        title: file_rw_group_title(stats.reads, stats.writes),
        subtitle,
        trailing: Some(file_rw_group_trailing(&stats)),
        icon: Some(icon.to_owned()),
        tone,
        default_open: false,
        live: false,
        children,
    }
}

fn event_call_id(event: &SessionEvent) -> &str {
    event
        .payload
        .get("call_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn file_rw_group_title(reads: usize, writes: usize) -> String {
    match (reads, writes) {
        (r, 0) => format!("Read {r} files"),
        (0, w) => format!("Updated {w} files"),
        (r, w) => {
            let w_label = if w == 1 { "1 write" } else { &format!("{w} writes") };
            let r_label = if r == 1 { "1 read" } else { &format!("{r} reads") };
            format!("{w_label}, {r_label}")
        }
    }
}

fn summarize_names(names: &[String]) -> String {
    if names.len() <= 3 {
        return names.join(", ");
    }
    let head = names[..3].join(", ");
    format!("{head} +{}", names.len() - 3)
}

fn file_rw_group_trailing(stats: &RwGroupStats) -> String {
    if stats.running {
        return "running".to_owned();
    }
    if stats.failed {
        return "failed".to_owned();
    }
    if stats.writes > 0 && stats.adds + stats.dels > 0 {
        return format!("+{} -{}", stats.adds, stats.dels);
    }
    "ok".to_owned()
}

fn collect_results(events: &[SessionEvent]) -> BTreeMap<String, ToolResult> {
    events
        .iter()
        .filter(|event| event.kind == "tool_result")
        .filter_map(|event| {
            let call_id = event.payload.get("call_id").and_then(Value::as_str)?;
            let result = event.payload.get("result")?;
            let parsed = ToolResult::deserialize(result).ok()?;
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

fn user_images(payload: &Value) -> Vec<ImageAttachment> {
    payload
        .get("images")
        .and_then(|value| Vec::<ImageAttachment>::deserialize(value).ok())
        .unwrap_or_default()
}

fn format_user_display_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    while cursor < text.len() {
        let Some(rel_start) = text[cursor..].find("[Image:") else {
            out.push_str(&text[cursor..]);
            break;
        };
        let start = cursor + rel_start;
        let Some(rel_end) = text[start..].find(']') else {
            out.push_str(&text[cursor..]);
            break;
        };
        let end = start + rel_end + 1;
        out.push_str(&text[cursor..start]);
        let token = &text[start..end];
        if let Some(name) = mention_display_name(token) {
            out.push('[');
            out.push_str(name);
            out.push(']');
        } else {
            out.push_str(token);
        }
        cursor = end;
    }
    out
}

fn mention_display_name(token: &str) -> Option<&str> {
    let inner = token.strip_prefix("[Image:")?.strip_suffix(']')?;
    let (name_part, _ref_part) = inner.rsplit_once("; ref=")?;
    let name = name_part.trim();
    (!name.is_empty()).then_some(name)
}

fn user_message(event: &SessionEvent) -> UiNode {
    let text = format_user_display_text(&content(&event.payload));
    user_row(&text, user_images(&event.payload), Some(event))
}

pub(crate) fn pending_message(draft: crate::pending::PendingUser) -> UiNode {
    let mut text = format_user_display_text(&draft.prompt);
    for name in draft.attachments {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&format!("[{name}]"));
    }
    user_row(&text, Vec::new(), None)
}

pub(crate) fn preview_message() -> UiNode {
    user_row("", Vec::new(), None)
}

fn user_row(text: &str, images: Vec<ImageAttachment>, event: Option<&SessionEvent>) -> UiNode {
    let id = event.map_or_else(|| "pending".to_owned(), |e| e.seq.to_string());
    let group = format!("msg-{id}");
    let row = user_bubble(&id, text, images);
    let actions = user_hover_actions(event, text, &group);
    nodes::boxed(
        NodeStyle {
            key: Some("user-turn".to_owned()),
            axis: Axis::Vertical,
            gap: Some(6),
            hover_group: Some(group),
            animation: Some(nodes::slide_up()),
            ..NodeStyle::default()
        },
        vec![row, actions],
    )
}

fn user_bubble(id: &str, display_text: &str, images: Vec<ImageAttachment>) -> UiNode {
    let mut bubble_children = Vec::new();
    if !images.is_empty() {
        bubble_children.push(UiNode::ImageGallery {
            id: format!("user-imgs-{id}"),
            images,
            thumb_size: Some(72),
        });
    }
    if bubble_children.is_empty() || !display_text.trim().is_empty() {
        bubble_children.push(UiNode::SelectableText {
            id: format!("user-{id}"),
            value: display_text.to_owned(),
            size: TextSize::Sm,
            tone: UiTone::Default,
        });
    }
    let bubble = nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(8),
            max_width: Some(560),
            padding_x: Some(14),
            padding_y: Some(10),
            radius: Some(16),
            bg: Some(SurfaceBg::UserBubble),
            ..NodeStyle::default()
        },
        bubble_children,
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

fn assistant_message(event: &SessionEvent, show_actions: bool) -> UiNode {
    let group_id = format!("msg-{}", event.seq);
    let text = content(&event.payload);
    let markdown = UiNode::Markdown {
        id: format!("assistant-{}", event.seq),
        content: text.clone(),
        stream_smooth: false,
    };
    let mut children = Vec::new();
    if let Some(summary) = event.payload["reasoning_summary"]
        .as_str()
        .filter(|s| !s.is_empty())
    {
        children.push(UiNode::Collapsible {
            id: format!("thought-{}", event.seq),
            title: "Thinking".into(),
            subtitle: None,
            trailing: None,
            icon: Some("sparkles".into()),
            tone: UiTone::Muted,
            default_open: false,
            live: false,
            children: vec![nodes::text(summary, TextSize::Sm, UiTone::Muted)],
        });
    }
    children.push(markdown);
    if show_actions {
        children.push(assistant_hover_actions(event.seq, &text, &group_id));
    }
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(6),
            key: Some("reply".to_owned()),
            hover_group: Some(group_id),
            animation: Some(nodes::slide_up()),
            ..NodeStyle::default()
        },
        children,
    )
}

fn user_hover_actions(event: Option<&SessionEvent>, text: &str, group_id: &str) -> UiNode {
    let mut actions = Vec::new();
    if let Some(event) = event {
        let copy = Action::new(&format!("msg-copy-{}", event.seq), "client.clipboard", "copy")
            .icon("copy")
            .tooltip("Copy message")
            .variant(ButtonVariant::CompactIcon)
            .payload(json!({ "text": text }))
            .build();
        let reference = format!("nacho://session/{}#seq-{}", event.session_id, event.seq);
        let link = Action::new(&format!("msg-link-{}", event.seq), "client.clipboard", "copy")
            .icon("link")
            .tooltip("Copy message link")
            .variant(ButtonVariant::CompactIcon)
            .payload(json!({ "text": reference }))
            .build();
        actions.extend([copy, link]);
    }
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            height: Some(22),
            justify: Some(Justify::End),
            align: Some(Align::Center),
            padding_x: Some(4),
            gap: Some(4),
            reveal_on_hover_group: Some(group_id.to_owned()),
            ..NodeStyle::default()
        },
        actions,
    )
}

fn assistant_hover_actions(seq: u64, text: &str, group_id: &str) -> UiNode {
    let copy = Action::new(&format!("msg-copy-{seq}"), "client.clipboard", "copy")
        .icon("copy")
        .tooltip("Copy response")
        .variant(ButtonVariant::CompactIcon)
        .payload(json!({ "text": text }))
        .build();
    let fork = Action::new(&format!("msg-fork-{seq}"), SERVICE, "fork_session")
        .icon("git-fork")
        .tooltip("Fork from this response")
        .variant(ButtonVariant::CompactIcon)
        .payload(json!({ "up_to_seq": seq }))
        .build();
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            justify: Some(Justify::Start),
            align: Some(Align::Center),
            gap: Some(4),
            reveal_on_hover_group: Some(group_id.to_owned()),
            ..NodeStyle::default()
        },
        vec![copy, fork],
    )
}

fn cancelled_note() -> UiNode {
    nodes::text("Stopped.", TextSize::Xs, UiTone::Muted)
}

fn empty_response_note(event: &SessionEvent) -> UiNode {
    let message = content(&event.payload);
    let text = if message.trim().is_empty() {
        "Model finished without returning a response."
    } else {
        &message
    };
    nodes::text(text, TextSize::Xs, UiTone::Muted)
}

fn error_note(event: &SessionEvent) -> UiNode {
    let raw = content(&event.payload);
    let message = crate::api::clean_error_message(&raw);
    let mut children = vec![nodes::text(&message, TextSize::Sm, UiTone::Danger)];
    if is_model_config_error(&message) {
        children.push(
            Action::new("error-model-settings", SERVICE, "set_settings_tab")
                .icon("sliders-horizontal")
                .label("Open Agents & Compute")
                .variant(ButtonVariant::Secondary)
                .payload(json!({ "tab": "agents" }))
                .build(),
        );
    }
    UiNode::Card {
        title: Some("Request failed".to_owned()),
        tone: UiTone::Danger,
        children,
    }
}

fn is_model_config_error(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("api key")
        || lower.contains("unauthorized")
        || lower.contains("authorization")
        || lower.contains("provider")
        || lower.contains("model")
        || lower.contains("token")
        || lower.contains("401")
        || lower.contains("403")
        || lower.contains("429")
}

fn changed_files(files: &BTreeMap<String, usize>) -> UiNode {
    let rows = files
        .iter()
        .map(|(path, len)| file_row(path, *len))
        .collect();
    UiNode::Collapsible {
        id: "chat-changed-files".to_owned(),
        title: "Workspace files".to_owned(),
        subtitle: None,
        trailing: Some(files.len().to_string()),
        icon: Some("file-diff".to_owned()),
        tone: UiTone::Muted,
        default_open: false,
        live: false,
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

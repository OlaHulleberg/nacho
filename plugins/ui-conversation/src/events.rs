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

#[derive(Debug, Clone, Default, Deserialize)]
struct ToolResult {
    #[serde(default)]
    ok: Option<bool>,
    #[serde(default)]
    summary: String,
    #[serde(default)]
    output: String,
    #[serde(default)]
    file_path: Option<String>,
    #[serde(default)]
    additions: u32,
    #[serde(default)]
    deletions: u32,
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

pub(crate) fn build(events: &[SessionEvent], files: &BTreeMap<String, usize>) -> Vec<UiNode> {
    let results = collect_results(events);
    let mut seen_calls = std::collections::HashSet::<String>::new();
    let mut nodes: Vec<UiNode> = Vec::new();
    let mut turn_items: Vec<UiNode> = Vec::new();
    let mut pending_tools: Vec<&SessionEvent> = Vec::new();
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
                nodes.push(user_message(event));
            }
            "assistant_message" => {
                let show_actions = !next_in_same_turn(&events[idx + 1..]);
                turn_items.push(assistant_message(event, show_actions));
            }
            "cancelled" => turn_items.push(cancelled_note()),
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
            "tool_call" | "assistant_message" | "cancelled" | "error" => return true,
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
    let first_seq = batch.first().map_or(0, |event| event.seq);
    out.push(nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(2),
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
    let group_id = format!("msg-{}", event.seq);
    let raw_text = content(&event.payload);
    let display_text = format_user_display_text(&raw_text);
    let images = user_images(&event.payload);
    let mut bubble_children = Vec::new();
    if !images.is_empty() {
        bubble_children.push(UiNode::ImageGallery {
            id: format!("user-imgs-{}", event.seq),
            images,
            thumb_size: Some(72),
        });
    }
    if !display_text.trim().is_empty() {
        bubble_children.push(UiNode::SelectableText {
            id: format!("user-{}", event.seq),
            value: display_text.clone(),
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
    let row = nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            justify: Some(Justify::End),
            ..NodeStyle::default()
        },
        vec![bubble],
    );
    let actions = user_hover_actions(event, &display_text, &group_id);
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(2),
            hover_group: Some(group_id),
            animation: Some(nodes::slide_up()),
            ..NodeStyle::default()
        },
        vec![row, actions],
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
    let mut children = vec![markdown];
    if show_actions {
        children.push(assistant_hover_actions(event.seq, &text, &group_id));
    }
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(2),
            hover_group: Some(group_id),
            animation: Some(nodes::slide_up()),
            ..NodeStyle::default()
        },
        children,
    )
}

fn user_hover_actions(event: &SessionEvent, text: &str, group_id: &str) -> UiNode {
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
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            justify: Some(Justify::End),
            align: Some(Align::Center),
            padding_x: Some(4),
            gap: Some(4),
            reveal_on_hover_group: Some(group_id.to_owned()),
            ..NodeStyle::default()
        },
        vec![copy, link],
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

fn tool_call(event: &SessionEvent, results: &BTreeMap<String, ToolResult>) -> UiNode {
    let call_id = event
        .payload
        .get("call_id")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let name = tool_name(event);
    let result = results.get(call_id);
    let succeeded = result.is_none_or(is_ok);
    let tone = if succeeded {
        UiTone::Default
    } else {
        UiTone::Danger
    };
    let mut children = call_input(event);
    if let Some(item) = result {
        children.extend(output(item));
    }
    let collapsible = UiNode::Collapsible {
        id: format!("tool-{call_id}"),
        title: tool_title(event, &name, result),
        subtitle: tool_subtitle(event, &name, result),
        trailing: Some(tool_trailing(&name, result)),
        icon: Some(tool_icon(&name, result).to_owned()),
        tone,
        default_open: false,
        live: false,
        children,
    };
    let links = spawned_thread_links(&name, result, call_id);
    if links.is_empty() {
        return collapsible;
    }
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(3),
            ..NodeStyle::default()
        },
        vec![
            collapsible,
            nodes::boxed(
                NodeStyle {
                    axis: Axis::Horizontal,
                    padding_x: Some(22),
                    gap: Some(6),
                    ..NodeStyle::default()
                },
                links,
            ),
        ],
    )
}

fn spawned_thread_links(name: &str, result: Option<&ToolResult>, call_id: &str) -> Vec<UiNode> {
    if !matches!(name, "swarm_add" | "delegate_task" | "launch_thread") {
        return Vec::new();
    }
    let Some(item) = result else {
        return Vec::new();
    };
    let Ok(parsed) = serde_json::from_str::<Value>(&item.output) else {
        return Vec::new();
    };
    let mut targets: Vec<(String, String)> = Vec::new();
    if let Some(arr) = parsed.get("spawned").and_then(Value::as_array) {
        for member in arr {
            if let (Some(n), Some(sid)) = (
                member.get("name").and_then(Value::as_str),
                member.get("session_id").and_then(Value::as_str),
            ) {
                targets.push((format!("Watch @{n}"), sid.to_owned()));
            }
        }
    }
    if let Some(sid) = parsed.pointer("/task/child_session_id").and_then(Value::as_str) {
        let label = parsed
            .pointer("/task/title")
            .and_then(Value::as_str)
            .map_or_else(|| "Watch subagent".to_owned(), |t| format!("Watch {t}"));
        targets.push((compact_snippet(&label, 30), sid.to_owned()));
    }
    if let Some(sid) = parsed.pointer("/session/id").and_then(Value::as_str) {
        let label = parsed
            .pointer("/session/title")
            .and_then(Value::as_str)
            .map_or_else(|| "Open thread".to_owned(), |t| format!("Open {t}"));
        targets.push((compact_snippet(&label, 30), sid.to_owned()));
    }
    targets
        .into_iter()
        .map(|(label, sid)| {
            Action::new(
                &format!("watch-{call_id}-{sid}"),
                "service.ui.sidebar",
                "select_session",
            )
            .icon("arrow-up-right")
            .label(&label)
            .variant(ButtonVariant::Ghost)
            .payload(json!({ "session_id": sid }))
            .build()
        })
        .collect()
}

fn is_ok(result: &ToolResult) -> bool {
    result
        .ok
        .unwrap_or_else(|| result.exit_code.is_none_or(|code| code == 0))
}

fn call_input(event: &SessionEvent) -> Vec<UiNode> {
    let code = event
        .payload
        .get("code")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !code.trim().is_empty() {
        let language = event
            .payload
            .get("language")
            .and_then(Value::as_str)
            .unwrap_or("shell");
        return vec![UiNode::Code {
            value: code.to_owned(),
            language: Some(language.to_owned()),
        }];
    }
    let Some(args) = event.payload.get("arguments") else {
        return Vec::new();
    };
    if args.is_null() {
        return Vec::new();
    }
    let formatted = serde_json::to_string_pretty(args).unwrap_or_else(|_| args.to_string());
    vec![UiNode::Code {
        value: formatted,
        language: Some("json".to_owned()),
    }]
}

fn arg_str<'a>(event: &'a SessionEvent, key: &str) -> Option<&'a str> {
    event
        .payload
        .get("arguments")
        .and_then(|args| args.get(key))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

fn arg_u64(event: &SessionEvent, key: &str) -> Option<u64> {
    event
        .payload
        .get("arguments")
        .and_then(|args| args.get(key))
        .and_then(Value::as_u64)
}

fn compact_snippet(text: &str, max_chars: usize) -> String {
    let first = text.lines().next().unwrap_or(text).trim();
    if first.chars().count() <= max_chars {
        return first.to_owned();
    }
    let prefix: String = first.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{prefix}…")
}

fn tool_title(event: &SessionEvent, name: &str, result: Option<&ToolResult>) -> String {
    match name {
        "read_file" | "write_file" | "edit_file" => arg_str(event, "path")
            .or_else(|| result.and_then(|item| item.file_path.as_deref()))
            .unwrap_or(name)
            .to_owned(),
        "run_command" | "code_exec" => {
            if let Some(desc) = arg_str(event, "description") {
                return desc.to_owned();
            }
            if let Some(cmd) = arg_str(event, "command") {
                return compact_snippet(cmd, 56);
            }
            if let Some(code) = arg_str(event, "code")
                .or_else(|| event.payload.get("code").and_then(Value::as_str))
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return compact_snippet(code, 56);
            }
            if name == "run_command" {
                "Run command".to_owned()
            } else {
                "Run script".to_owned()
            }
        }
        "list_files" => arg_str(event, "path")
            .map_or_else(|| "List files".to_owned(), |path| format!("List {path}")),
        "search_files" => arg_str(event, "query")
            .map_or_else(|| "Search files".to_owned(), |q| format!("Search \"{q}\"")),
        other => orchestration_tool_title(event, other),
    }
}

fn orchestration_tool_title(event: &SessionEvent, name: &str) -> String {
    match name {
        "delegate_task" => arg_str(event, "title")
            .or_else(|| arg_str(event, "task"))
            .map_or_else(
                || "Delegate subagent".to_owned(),
                |text| format!("Delegate: {}", compact_snippet(text, 44)),
            ),
        "task_status" => arg_str(event, "task_id")
            .map_or_else(|| "Check subagent".to_owned(), |id| format!("Status {id}")),
        "task_cancel" => arg_str(event, "task_id")
            .map_or_else(|| "Cancel subagent".to_owned(), |id| format!("Cancel {id}")),
        "launch_thread" => arg_str(event, "title")
            .map_or_else(|| "Launch thread".to_owned(), |t| format!("Launch \"{t}\"")),
        "list_threads" => "List threads".to_owned(),
        "read_thread" => arg_str(event, "thread_id")
            .map_or_else(|| "Read thread".to_owned(), |id| format!("Read {id}")),
        "send_to_thread" => arg_str(event, "thread_id")
            .map_or_else(|| "Message thread".to_owned(), |id| format!("Send to {id}")),
        "wait_thread" => arg_str(event, "thread_id")
            .map_or_else(|| "Wait for thread".to_owned(), |id| format!("Wait {id}")),
        "swarm_title" => arg_str(event, "title")
            .map_or_else(|| "Name swarm".to_owned(), |t| format!("Swarm: {t}")),
        "swarm_add" => arg_str(event, "name")
            .map_or_else(|| "Spawn swarm worker".to_owned(), |n| format!("Spawn @{n}")),
        "swarm_post" => arg_str(event, "body").map_or_else(
            || "Post to swarm".to_owned(),
            |body| format!("Board: {}", compact_snippet(body, 48)),
        ),
        "swarm_read" => "Read swarm board".to_owned(),
        "swarm_status" => "Swarm status".to_owned(),
        "swarm_kill" => arg_str(event, "name")
            .map_or_else(|| "Stop worker".to_owned(), |n| format!("Kill @{n}")),
        _ => name.to_owned(),
    }
}

fn tool_subtitle(
    event: &SessionEvent,
    name: &str,
    result: Option<&ToolResult>,
) -> Option<String> {
    if name == "read_file" {
        return match (arg_u64(event, "start_line"), arg_u64(event, "end_line")) {
            (Some(start), Some(end)) => Some(format!("L{start}-{end}")),
            (Some(start), None) => Some(format!("L{start}+")),
            _ => None,
        };
    }
    if matches!(name, "write_file" | "edit_file") {
        return None;
    }
    if matches!(name, "run_command" | "code_exec") {
        let tier = result.and_then(|item| backend_tier(&item.backend_used));
        if let Some(item) = result
            && !is_ok(item)
        {
            return match (tier, item.exit_code.filter(|&code| code != 0)) {
                (Some(label), Some(code)) => Some(format!("{label} · exit {code}")),
                (None, Some(code)) => Some(format!("exit {code}")),
                (Some(label), None) => Some(label.to_owned()),
                (None, None) => None,
            };
        }
        return tier.map(str::to_owned);
    }
    let item = result?;
    if !item.summary.is_empty() {
        return Some(item.summary.clone());
    }
    if !item.backend_used.is_empty() {
        return Some(item.backend_used.clone());
    }
    item.file_path.clone()
}

fn backend_tier(backend: &str) -> Option<&'static str> {
    let lower = backend.to_ascii_lowercase();
    if lower.contains("container") {
        Some("container")
    } else if lower.contains("shell") || lower.contains("isolate") {
        Some("isolate")
    } else if lower.contains("wasm") {
        Some("wasm")
    } else {
        None
    }
}

fn tool_trailing(name: &str, result: Option<&ToolResult>) -> String {
    let Some(item) = result else {
        return "running".to_owned();
    };
    if item.additions + item.deletions > 0 {
        return format!("+{} -{}", item.additions, item.deletions);
    }
    if matches!(name, "write_file" | "edit_file") && is_ok(item) {
        return "+0 -0".to_owned();
    }
    if item.ok.is_some() {
        return if is_ok(item) { "ok" } else { "failed" }.to_owned();
    }
    match item.exit_code {
        Some(0) | None => "ok".to_owned(),
        Some(code) => format!("exit {code}"),
    }
}

fn tool_icon(name: &str, result: Option<&ToolResult>) -> &'static str {
    match name {
        "read_file" => "eye",
        "write_file" | "edit_file" => "file-pen-line",
        "list_files" => "folder",
        "search_files" => "search",
        "web_fetch" => "globe",
        "delegate_task" | "task_status" | "task_cancel" => "bot",
        "launch_thread" | "list_threads" | "read_thread" | "send_to_thread" | "wait_thread" => {
            "git-fork"
        }
        "swarm_title" | "swarm_add" | "swarm_post" | "swarm_read" | "swarm_status"
        | "swarm_kill" => "users",
        "run_command" | "code_exec" => "terminal",
        _ => match result {
            Some(item) if !item.files_modified.is_empty() || item.file_path.is_some() => {
                "file-pen-line"
            }
            _ => "terminal",
        },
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
    if !result.output.is_empty() {
        children.push(UiNode::Code {
            value: result.output.clone(),
            language: None,
        });
    }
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
    let message = content(&event.payload);
    let mut children = vec![nodes::text(&message, TextSize::Sm, UiTone::Danger)];
    if is_model_config_error(&message) {
        children.push(
            Action::new("error-model-settings", "service.ui.shell", "set_view")
                .icon("sliders-horizontal")
                .label("Open Model Settings")
                .variant(ButtonVariant::Secondary)
                .payload(json!({ "view": "settings" }))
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
        || lower.contains("provider")
        || lower.contains("model")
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

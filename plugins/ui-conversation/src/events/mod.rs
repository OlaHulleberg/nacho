pub(crate) mod attachments;
mod execution;
mod model_switch;
mod patch;
pub(crate) mod subagents;
mod timestamps;
mod tool_icons;
mod tools;
mod turns;

use std::collections::{BTreeMap, BTreeSet};

use nacho_contracts::agent::{AgentSource, AutomationSource};
use nacho_contracts::llm::ImageAttachment;
use nacho_contracts::orchestration::TaskView;
use nacho_contracts::session::SessionEvent;
use nacho_contracts::ui::{
    Align, Axis, ButtonVariant, Justify, NodeStyle, SurfaceBg, TextSize, UiNode, UiTone,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::manifest::SERVICE;
use crate::nodes::{self, Action};
use crate::providers::ProvidersView;

use self::timestamps::stamp;
use self::tools::{arg_str, is_ok, tool_call, tool_name};

#[derive(Debug, Clone, Default, Deserialize)]
pub(super) struct ToolResult {
    #[serde(skip)]
    stopped: bool,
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
    backend_used: Option<String>,
    #[serde(default)]
    files_modified: Vec<String>,
}

#[derive(Debug, Default)]
pub(super) struct ToolIndex<'a> {
    image_results: BTreeMap<u64, &'a SessionEvent>,
    pub(super) results: BTreeMap<u64, ToolResult>,
    pub(super) duplicate_calls: BTreeSet<u64>,
    pub(super) duplicate_ids: BTreeSet<u64>,
}

impl ToolIndex<'_> {
    pub(super) fn result(&self, event: &SessionEvent) -> Option<&ToolResult> {
        self.results.get(&event.seq)
    }

    pub(super) fn ui_id(&self, event: &SessionEvent, prefix: &str) -> String {
        let id = event_call_id(event);
        if self.duplicate_ids.contains(&event.seq) {
            format!("{prefix}-{}-{id}", event.seq)
        } else {
            format!("{prefix}-{id}")
        }
    }
}

pub(crate) struct SubagentsInput<'a> {
    pub(crate) tasks: &'a [TaskView],
    pub(crate) expanded: &'a BTreeSet<String>,
    pub(crate) now_ms: u64,
}

#[cfg(test)]
pub(crate) fn build(
    events: &[SessionEvent],
    files: &BTreeMap<String, usize>,
    providers: &ProvidersView,
) -> Vec<UiNode> {
    let expanded = BTreeSet::new();
    build_with_subagents(
        events,
        files,
        providers,
        SubagentsInput {
            tasks: &[],
            expanded: &expanded,
            now_ms: subagents::now_ms(),
        },
    )
}

#[cfg(test)]
pub(crate) fn build_with_subagents(
    events: &[SessionEvent],
    files: &BTreeMap<String, usize>,
    providers: &ProvidersView,
    sub: SubagentsInput<'_>,
) -> Vec<UiNode> {
    build_history(events, files, providers, sub, false).nodes
}

#[derive(Debug, Clone, Default)]
pub(crate) struct History {
    pub nodes: Vec<UiNode>,
    pub exec_targets: BTreeMap<String, String>,
}

pub(crate) fn build_history(
    events: &[SessionEvent],
    files: &BTreeMap<String, usize>,
    providers: &ProvidersView,
    sub: SubagentsInput<'_>,
    running: bool,
) -> History {
    let tools = collect_tools(events);
    let plan = subagents::GroupPlan::build(events, sub.tasks, &tools, sub.expanded);
    let ctx = ToolRunCtx {
        tools: &tools,
        plan: &plan,
        providers,
        now_ms: sub.now_ms,
    };
    let mut nodes = render_events(events, ctx, running);
    if !files.is_empty() {
        nodes.push(changed_files(files));
    }
    let exec_targets = events
        .iter()
        .filter(|e| e.kind == "tool_call" && !tools.duplicate_calls.contains(&e.seq))
        .filter(|e| tools.result(e).is_none() && execution::is_exec(tool_name(e)))
        .map(|e| (event_call_id(e).to_owned(), execution::card_id(e)))
        .collect();
    History {
        nodes,
        exec_targets,
    }
}

fn render_events(events: &[SessionEvent], ctx: ToolRunCtx<'_>, running: bool) -> Vec<UiNode> {
    let mut state = EventRenderState {
        ctx,
        emitted_groups: BTreeSet::new(),
        nodes: Vec::new(),
        turn_items: Vec::new(),
        pending_tools: Vec::new(),
        attachments: attachments::Outputs::default(),
        last_model: None,
    };
    let mut turns = events.chunk_by(|_, next| next.kind != "user_message").peekable();
    while let Some(turn) = turns.next() {
        let settled = !running || turns.peek().is_some();
        state.render_turn(turn, events, settled);
    }
    state.nodes
}

struct EventRenderState<'a> {
    ctx: ToolRunCtx<'a>,
    emitted_groups: BTreeSet<usize>,
    nodes: Vec<UiNode>,
    turn_items: Vec<UiNode>,
    pending_tools: Vec<&'a SessionEvent>,
    attachments: attachments::Outputs,
    last_model: Option<model_switch::TurnModelMeta>,
}

impl<'a> EventRenderState<'a> {
    fn render_turn(&mut self, turn: &'a [SessionEvent], events: &[SessionEvent], settled: bool) {
        let terminal = turns::terminal(turn);
        for event in turn {
            match event.kind.as_str() {
                "user_message" => self.apply_user_message(event),
                "tool_call" => self.record_call(event),
                "assistant_attachment" => self.attachments.record(event),
                "assistant_message" | "reasoning_summary" => {
                    self.flush_tools();
                    if let Some(summary) = turns::summary(event) {
                        self.turn_items.push(stamp(event, summary));
                    }
                    if event.kind == "assistant_message" {
                        let last = terminal.is_some_and(|end| end.seq == event.seq);
                        self.turn_items.push(assistant_message(event, last, &self.attachments));
                    }
                }
                "cancelled" | "empty_response" | "error" => {
                    self.flush_tools();
                    let note = match event.kind.as_str() {
                        "cancelled" => cancelled_note(),
                        "empty_response" => empty_response_note(event),
                        _ => error_note(event, retry_source(events, event.seq).is_some()),
                    };
                    self.turn_items.push(stamp(event, note));
                }
                _ => {}
            }
        }
        self.flush_tools();
        if settled && let Some(end) = terminal {
            turns::fold(&mut self.turn_items, turn, end);
        }
        self.attachments = attachments::Outputs::default();
        flush_assistant_turn(&mut self.turn_items, &mut self.nodes);
    }

    fn record_call(&mut self, event: &'a SessionEvent) {
        if !self.ctx.tools.duplicate_calls.contains(&event.seq) {
            self.pending_tools.push(event);
        }
    }

    fn flush_tools(&mut self) {
        if self.pending_tools.is_empty() {
            return;
        }
        flush_tool_run(
            &mut self.pending_tools,
            &self.ctx,
            &mut self.emitted_groups,
            &mut self.turn_items,
        );
    }

    fn apply_user_message(&mut self, event: &SessionEvent) {
        if is_internal_wakeup(event) {
            return;
        }
        if let Some(current) = model_switch::extract(event) {
            if let Some(prev) = &self.last_model
                && prev != &current
            {
                let switch = model_switch::render_switch(prev, &current, self.ctx.providers);
                self.nodes.push(stamp(event, switch));
            }
            self.last_model = Some(current);
        }
        self.nodes.push(stamp(event, user_message(event)));
    }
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

struct ToolRunCtx<'a> {
    tools: &'a ToolIndex<'a>,
    plan: &'a subagents::GroupPlan,
    providers: &'a ProvidersView,
    now_ms: u64,
}

fn flush_tool_run(
    pending: &mut Vec<&SessionEvent>,
    ctx: &ToolRunCtx<'_>,
    emitted_groups: &mut BTreeSet<usize>,
    out: &mut Vec<UiNode>,
) {
    if pending.is_empty() {
        return;
    }
    let batch = std::mem::take(pending);
    let rows = build_tool_rows(&batch, ctx, emitted_groups);
    if rows.is_empty() {
        return;
    }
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

fn build_tool_rows(
    batch: &[&SessionEvent],
    ctx: &ToolRunCtx<'_>,
    emitted_groups: &mut BTreeSet<usize>,
) -> Vec<UiNode> {
    let mut rows = Vec::new();
    let mut emitted_files = BTreeSet::new();
    for event in batch {
        push_group_card(event, ctx, emitted_groups, &mut rows);
        if ctx.plan.hidden_seqs.contains(&event.seq) {
            continue;
        }
        match FileKind::of(event) {
            Some(kind) if emitted_files.insert(kind) => {
                push_file_rows(batch, ctx, kind, &mut rows);
            }
            Some(_) => {}
            None => {
                rows.push(tool_call(event, ctx.tools));
                push_tool_images(&[event], ctx.tools, &mut rows);
            }
        }
    }
    rows
}

fn push_group_card(
    event: &SessionEvent,
    ctx: &ToolRunCtx<'_>,
    emitted_groups: &mut BTreeSet<usize>,
    rows: &mut Vec<UiNode>,
) {
    let Some(index) = ctx.plan.first_seq.get(&event.seq).copied() else {
        return;
    };
    if !emitted_groups.insert(index) {
        return;
    }
    if let Some(group) = ctx.plan.groups.get(index) {
        let expanded = ctx.plan.expanded.contains(&group.key);
        let card = subagents::card(group, ctx.providers, ctx.now_ms, expanded);
        rows.push(stamp(event, card));
    }
}

pub(crate) fn has_active_tool(nodes: &[UiNode]) -> bool {
    nodes.iter().rev().any(|node| match node {
        UiNode::Collapsible { live, .. } => *live,
        UiNode::Box { children, .. } => has_active_tool(children),
        _ => false,
    })
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum FileKind {
    Read,
    Edit,
}

impl FileKind {
    fn of(event: &SessionEvent) -> Option<Self> {
        match tool_name(event) {
            "read_file" => Some(Self::Read),
            "write_file" | "edit_file" => Some(Self::Edit),
            _ => None,
        }
    }

    fn group_title(self, count: usize) -> String {
        match self {
            Self::Read => format!("Read {count} files"),
            Self::Edit => format!("Edited {count} files"),
        }
    }
}

fn push_tool_images(calls: &[&SessionEvent], tools: &ToolIndex, rows: &mut Vec<UiNode>) {
    let mut results = calls
        .iter()
        .filter_map(|call| tools.image_results.get(&call.seq).copied())
        .peekable();
    let Some(&first) = results.peek() else {
        return;
    };
    let images: Vec<_> = results
        .flat_map(|event| payload_images(&event.payload["result"]))
        .collect();
    if !images.is_empty() {
        let gallery = UiNode::ImageGallery {
            id: tools.ui_id(calls[0], "tool-imgs"),
            images,
            thumb_size: Some(112),
        };
        rows.push(stamp(first, gallery));
    }
}

fn push_file_rows(
    batch: &[&SessionEvent],
    ctx: &ToolRunCtx<'_>,
    kind: FileKind,
    rows: &mut Vec<UiNode>,
) {
    let group: Vec<_> = batch
        .iter()
        .copied()
        .filter(|event| {
            !ctx.plan.hidden_seqs.contains(&event.seq) && FileKind::of(event) == Some(kind)
        })
        .collect();
    match group.as_slice() {
        [] => return,
        [call] => rows.push(tool_call(call, ctx.tools)),
        [first, ..] => {
            let card = file_group(&group, ctx.tools, kind);
            rows.push(timestamps::group(first, group.iter().copied(), card));
        }
    }
    push_tool_images(&group, ctx.tools, rows);
}

#[derive(Default, PartialEq, Eq)]
enum GroupStatus {
    #[default]
    Complete,
    Running,
    Stopped,
    Failed,
}

#[derive(Default)]
struct FileGroupStats {
    adds: u32,
    dels: u32,
    status: GroupStatus,
    names: Vec<String>,
}

impl FileGroupStats {
    fn collect(group: &[&SessionEvent], tools: &ToolIndex) -> Self {
        let mut stats = Self::default();
        for event in group {
            stats.record(event, tools);
        }
        stats
    }

    fn record(&mut self, event: &SessionEvent, tools: &ToolIndex) {
        let result = tools.result(event);
        match result {
            None if self.status == GroupStatus::Complete => self.status = GroupStatus::Running,
            None => {}
            Some(item) => {
                if !is_ok(item) {
                    self.status = GroupStatus::Failed;
                } else if item.stopped && self.status != GroupStatus::Failed {
                    self.status = GroupStatus::Stopped;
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

fn file_group(group: &[&SessionEvent], tools: &ToolIndex, kind: FileKind) -> UiNode {
    let stats = FileGroupStats::collect(group, tools);
    let id = group.first().map_or_else(
        || "tool-rw-group-group".to_owned(),
        |e| tools.ui_id(e, "tool-rw-group"),
    );
    let children = group.iter().map(|e| tool_call(e, tools)).collect();
    let subtitle = (!stats.names.is_empty()).then(|| summarize_names(&stats.names));
    let tone = if stats.status == GroupStatus::Failed {
        UiTone::Danger
    } else {
        UiTone::Default
    };
    UiNode::Collapsible {
        id,
        title: kind.group_title(group.len()),
        subtitle,
        trailing: Some(file_group_trailing(kind, &stats)),
        icon: Some(tool_icons::FILES.svg()),
        tone,
        default_open: false,
        live: stats.status == GroupStatus::Running,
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

fn summarize_names(names: &[String]) -> String {
    if names.len() <= 3 {
        return names.join(", ");
    }
    let head = names[..3].join(", ");
    format!("{head} +{}", names.len() - 3)
}

fn file_group_trailing(kind: FileKind, stats: &FileGroupStats) -> String {
    match stats.status {
        GroupStatus::Stopped => "stopped".into(),
        GroupStatus::Running => "running".into(),
        GroupStatus::Failed => "failed".into(),
        GroupStatus::Complete
            if kind == FileKind::Edit && (stats.adds > 0 || stats.dels > 0) =>
        {
            format!("+{} -{}", stats.adds, stats.dels)
        }
        GroupStatus::Complete => "ok".into(),
    }
}

fn collect_tools(events: &[SessionEvent]) -> ToolIndex<'_> {
    let mut index = ToolIndex::default();
    let mut pending: BTreeMap<&str, u64> = BTreeMap::new();
    let mut used_ids: BTreeSet<&str> = BTreeSet::new();
    for event in events {
        let id = event_call_id(event);
        match event.kind.as_str() {
            "tool_call" => {
                if !id.is_empty() && pending.contains_key(id) {
                    index.duplicate_calls.insert(event.seq);
                } else if !id.is_empty() {
                    pending.insert(id, event.seq);
                    if !used_ids.insert(id) {
                        index.duplicate_ids.insert(event.seq);
                    }
                }
            }
            "tool_result" => {
                if let Some(call_seq) = pending.remove(id)
                    && let Ok(mut result) = ToolResult::deserialize(&event.payload["result"])
                {
                    result.ok = result.ok.or_else(|| event.payload["ok"].as_bool());
                    let payload = &event.payload["result"];
                    if is_ok(&result) && payload["images"].is_array() {
                        index.image_results.insert(call_seq, event);
                    }
                    index.results.insert(call_seq, result);
                }
            }
            "cancelled" | "error" | "user_message" => {
                for (_, call_seq) in std::mem::take(&mut pending) {
                    index.results.insert(
                        call_seq,
                        ToolResult {
                            stopped: event.kind == "cancelled",
                            ok: (event.kind != "cancelled").then_some(false),
                            ..Default::default()
                        },
                    );
                }
            }
            _ => {}
        }
    }
    index
}

pub(crate) fn latest_context_snapshot(events: &[SessionEvent]) -> Option<(u64, Option<u64>)> {
    events.iter().rev().find_map(|event| {
        if event.kind != "context_updated" {
            return None;
        }
        let tokens = event.payload.get("prompt_tokens").and_then(Value::as_u64)?;
        let window = event
            .payload
            .get("context_window")
            .and_then(Value::as_u64)
            .filter(|&v| v > 0);
        Some((tokens, window))
    })
}

pub(crate) fn is_internal_wakeup(event: &SessionEvent) -> bool {
    if event.kind != "user_message" {
        return false;
    }
    if event.payload.get("internal").and_then(Value::as_bool) == Some(true)
        || event.payload.get("source").and_then(Value::as_str) == Some("delegated_wakeup")
    {
        return true;
    }
    event.payload.get("automation").is_none()
        && event.payload.get("agent").is_none()
        && content(&event.payload)
            .trim_start()
            .starts_with("[Delegated Subagent Results]")
}

fn content(payload: &Value) -> String {
    payload
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn payload_images(payload: &Value) -> Vec<ImageAttachment> {
    payload["images"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|image| ImageAttachment::deserialize(image).ok())
        .filter(|image| !image.data_base64.is_empty())
        .collect()
}

pub(crate) fn display_title(text: &str) -> String {
    format_mentions(text, false)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn format_user_display_text(text: &str) -> String {
    format_mentions(text, true)
}

fn format_mentions(text: &str, show_names: bool) -> String {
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
        match mention_display_name(token) {
            Some(name) if show_names => {
                out.push('[');
                out.push_str(name);
                out.push(']');
            }
            Some(_) => out.push(' '),
            None => out.push_str(token),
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

fn attributed_bubble(
    event: &SessionEvent,
    title: &str,
    icon: &str,
    sender: &str,
    trailing: Option<String>,
) -> UiNode {
    let summary = sender.split_whitespace().collect::<Vec<_>>().join(" ");
    let text = content(&event.payload);
    let id = format!("{}-{}-{}", title.to_ascii_lowercase(), event.session_id, event.seq);
    let fold = UiNode::Collapsible {
        id: id.clone(),
        title: title.into(),
        subtitle: Some(summary.chars().take(80).collect()),
        trailing,
        icon: Some(icon.into()),
        tone: UiTone::Default,
        default_open: false,
        live: false,
        children: vec![
            UiNode::SelectableText {
                id: format!("{id}-prompt"),
                value: text.clone(),
                size: TextSize::Sm,
                tone: UiTone::Default,
            },
            user_hover_actions(Some(event), &text, &id),
        ],
    };
    let bubble = nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            hover_group: Some(id),
            max_width: Some(560),
            padding_x: Some(14),
            padding_y: Some(10),
            radius: Some(16),
            bg: Some(SurfaceBg::UserBubble),
            ..NodeStyle::default()
        },
        vec![fold],
    );
    nodes::boxed(
        NodeStyle {
            key: Some("user-turn".to_owned()),
            axis: Axis::Horizontal,
            justify: Some(Justify::End),
            ..NodeStyle::default()
        },
        vec![bubble],
    )
}

fn user_message(event: &SessionEvent) -> UiNode {
    if let Some(value) = event.payload.get("automation")
        && let Ok(source) = AutomationSource::deserialize(value)
    {
        return attributed_bubble(event, "Automation", "clock", &source.name, source.event);
    }
    if let Some(value) = event.payload.get("agent")
        && let Ok(source) = AgentSource::deserialize(value)
        && !source.session_id.trim().is_empty()
    {
        let sender = source.title.as_deref().filter(|s| !s.trim().is_empty());
        return attributed_bubble(event, "Agent", "bot", sender.unwrap_or(&source.session_id), None);
    }
    let images = payload_images(&event.payload);
    let names = event.payload["attachments"]
        .as_array()
        .into_iter()
        .flatten()
        .chain(event.payload["audio"].as_array().into_iter().flatten())
        .filter(|file| !images.iter().any(|img| img.id == file["id"]))
        .filter_map(|file| file["name"].as_str());
    let text = message_text(&content(&event.payload), names);
    user_row(&text, images, Some(event))
}

pub(crate) fn pending_message(draft: crate::pending::PendingUser) -> UiNode {
    let text = message_text(&draft.prompt, draft.attachments.iter().map(String::as_str));
    user_row(&text, Vec::new(), None)
}

fn message_text<'a>(prompt: &str, names: impl Iterator<Item = &'a str>) -> String {
    let mut text = format_user_display_text(prompt);
    for name in names {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&format!("[{name}]"));
    }
    text
}

pub(crate) fn preview_message() -> UiNode {
    user_row("", Vec::new(), None)
}

fn user_row(text: &str, images: Vec<ImageAttachment>, event: Option<&SessionEvent>) -> UiNode {
    let id = event.map_or_else(|| "pending".to_owned(), |e| e.seq.to_string());
    let group = format!("msg-{id}");
    let row = user_bubble(&id, text, images);
    let actions = user_hover_actions(event, text, &group);
    let mut arrival = nodes::slide_up();
    arrival.duration_ms = 80;
    nodes::boxed(
        NodeStyle {
            key: Some("user-turn".to_owned()),
            axis: Axis::Vertical,
            gap: Some(6),
            hover_group: Some(group),
            animation: Some(arrival),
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

fn assistant_message(event: &SessionEvent, show_actions: bool, files: &attachments::Outputs) -> UiNode {
    let group_id = format!("msg-{}", event.seq);
    let text = content(&event.payload);
    let markdown = UiNode::Markdown {
        id: format!("assistant-{}", event.seq),
        content: text.clone(),
        stream_smooth: false,
    };
    let mut children = Vec::new();
    children.push(markdown);
    if show_actions {
        children.extend(files.section(event));
        children.push(assistant_hover_actions(event.seq, &text, &group_id));
    }
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(6),
            key: Some("reply".to_owned()),
            hover_timestamp_ms: timestamps::time(event),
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

pub(crate) fn retry_source(events: &[SessionEvent], seq: u64) -> Option<&SessionEvent> {
    let [.., prompt, failure] = events else {
        return None;
    };
    (failure.kind == "error"
        && failure.seq == seq
        && prompt.kind == "user_message"
        && !is_internal_wakeup(prompt)
        && prompt.session_id == failure.session_id)
        .then_some(prompt)
}

fn error_note(event: &SessionEvent, retryable: bool) -> UiNode {
    let raw = content(&event.payload);
    let message = crate::api::clean_error_message(&raw);
    let mut children = vec![UiNode::Collapsible {
        id: format!("request-diagnostics-{}", event.seq),
        title: "Diagnostics".into(),
        subtitle: None,
        trailing: None,
        icon: None,
        tone: UiTone::Muted,
        default_open: false,
        live: false,
        children: vec![nodes::text(&message, TextSize::Sm, UiTone::Danger)],
    }];
    if retryable {
        children.push(
            Action::new(
                &format!("retry-{}", event.seq),
                SERVICE,
                "send_quick_prompt",
            )
            .label("Retry")
            .variant(ButtonVariant::Secondary)
            .payload(json!({"session_id": event.session_id, "retry_seq": event.seq}))
            .build(),
        );
    }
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
        || lower.contains("missing provider")
        || lower.contains("model not found")
        || lower.contains("401")
        || lower.contains("403")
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

#[cfg(test)]
mod tests {
    use super::*;

    fn event(seq: u64, kind: &str, payload: Value) -> SessionEvent {
        SessionEvent {
            seq,
            kind: kind.into(),
            session_id: "thread".into(),
            payload,
        }
    }

    #[test]
    fn only_attributed_prompts_render_as_folded_automation_bubbles() {
        let prompt = "Automation: Review #1";
        let mut wake = event(42, "user_message", json!({"content":prompt}));
        assert!(!json!(user_message(&wake)).to_string().contains("automation-thread-42"));
        wake.payload["automation"] = json!({
            "name":"New PRs", "id":"a", "kind":"listener", "event":"pull_request"
        });
        let bubble = json!(user_message(&wake));
        let fold = &bubble["children"][0]["children"][0];
        assert_eq!(fold["id"], "automation-thread-42");
        assert_eq!(fold["title"], "Automation");
        assert_eq!(fold["subtitle"], "New PRs");
        assert_eq!(fold["trailing"], "pull_request");
        assert_eq!(fold["default_open"], false);
        assert_eq!(fold["children"][0]["value"], prompt);
    }

    #[test]
    fn only_attributed_agent_prompts_fold_even_with_identical_text() {
        let prompt = "Agent: check this\n[image]";
        let plain = event(1, "user_message", json!({"content": prompt}));
        let sent = event(2, "user_message", json!({
            "content": prompt,
            "agent": {"session_id": "sender", "title": "Code\n  review"},
            "timestamp_ms": 1234
        }));
        let tree = json!(build(&[plain, sent], &BTreeMap::new(), &providers()));
        assert_eq!(count_type(&tree[0], "collapsible"), 0);
        assert!(tree[0].to_string().contains("user-1"));
        let fold = find_node(&tree[1], "collapsible", "Agent").unwrap();
        assert_eq!(fold["id"], "agent-thread-2");
        assert_eq!(fold["subtitle"], "Code review");
        assert_eq!(fold["icon"], "bot");
        assert_eq!(fold["default_open"], false);
        assert_eq!(fold["children"][0]["value"], prompt);
        assert_eq!(tree[1]["style"]["hover_timestamp_ms"], 1234);
        let actions = fold["children"][1].to_string();
        assert!(actions.contains("msg-copy-2"));
        assert!(actions.contains("nacho://session/thread#seq-2"));
    }

    #[test]
    fn agent_attribution_uses_id_fallback_and_respects_internal_wakeups() {
        let mut msg = event(3, "user_message", json!({
            "content": "[Delegated Subagent Results] quoted by a peer",
            "agent": {"session_id": "sender"}
        }));
        assert!(!is_internal_wakeup(&msg));
        let bubble = json!(user_message(&msg));
        let fold = find_node(&bubble, "collapsible", "Agent").unwrap();
        assert_eq!(fold["subtitle"], "sender");
        msg.payload["internal"] = json!(true);
        assert!(is_internal_wakeup(&msg));
        msg.payload["agent"] = json!({"title": "Not a sender"});
        assert_eq!(count_type(&json!(user_message(&msg)), "collapsible"), 0);
    }

    #[test]
    fn image_tokens_leave_titles_but_plain_brackets_stay() {
        let text = "Compare [Image: one.png; ref=img_1] and [Image: two.png; ref=img_2] [draft]";
        assert_eq!(display_title(text), "Compare and [draft]");
        assert_eq!(display_title("[Image: text]"), "[Image: text]");
        assert_eq!(display_title("[Image: one.png; ref=img_1]"), "");
    }

    #[test]
    fn active_command_has_one_status_and_visible_command_inside_collapsed_card() {
        let call = event(
            1,
            "tool_call",
            json!({
                "call_id":"command", "name":"run_command", "code":"echo sample",
                "arguments":{"command":"echo sample"}
            }),
        );
        let running = tool_call(&call, &ToolIndex::default());
        assert!(has_active_tool(std::slice::from_ref(&running)));
        let value = json!(running);
        assert_eq!(value["title"], "echo sample");
        assert_eq!(value["icon"], tool_icons::SHELL.svg());
        assert_eq!(value["trailing"], "running");
        assert_eq!(value["default_open"], false);
        assert_eq!(
            value["children"][0]["children"][0]["value"],
            "$ echo sample"
        );
        let events = [call.clone(), event(2, "cancelled", Value::Null)];
        let stopped = collect_tools(&events);
        assert_eq!(json!(tool_call(&call, &stopped))["trailing"], "stopped");
        let failure = event(
            2,
            "tool_result",
            json!({
                "call_id":"command","ok":false,"result":{"summary":"Could not start"}
            }),
        );
        let events = [call.clone(), failure];
        let failed = collect_tools(&events);
        let row = json!(tool_call(&call, &failed));
        assert_eq!(row["trailing"], "failed");
        assert_eq!(row["tone"], "danger");
        assert_eq!(row["default_open"], false);
    }

    #[test]
    fn tool_rows_lead_with_the_target_and_keep_namespaced_details() {
        for (name, args, title, icon) in [
            ("read_file", json!({"path":"a.rs"}), "a.rs", "Read file"),
            ("write_file", json!({"path":"a.rs"}), "Edited a.rs", "Write file"),
            ("edit_file", json!({"path":"./a.rs"}), "Edited a.rs", "Edit file"),
            ("list_files", json!({"path":"src"}), "src", "List files"),
            ("search_files", json!({"query":"needle"}), "needle", "Search files"),
            ("web_fetch", json!({"url":"https://user@example.com/@docs?key=hidden"}), "example.com/@docs", "Fetch page"),
            ("mcp__bridge__send_to_thread", json!({"thread_id":"one"}), "one", "Send to thread"),
            ("set_thread_archived", json!({"thread_id":"two","archived":true}), "two", "Archive or restore thread"),
            ("bridge:swarm_add", json!({"name":"scout"}), "@scout", "Add worker"),
            ("mcp__bridge__lookup", json!({}), "mcp__bridge__lookup", "Connected tool"),
            ("custom_action", json!({}), "custom_action", "Tool"),
        ] {
            let call = event(1, "tool_call", json!({"name":name, "arguments":args}));
            let card = json!(tool_call(&call, &ToolIndex::default()));
            assert_eq!(card["title"], title, "{name}");
            assert_eq!(card["children"][0]["subtitle"], name);
            assert_eq!(card["default_open"], false);
            assert!(card["icon"].as_str().is_some_and(|svg| svg.contains(icon)), "{name}");
        }
    }

    #[test]
    fn web_search_results_render_as_markdown() {
        let history = vec![
            event(
                1,
                "tool_call",
                json!({"call_id":"w1", "name":"web_search", "arguments":{"query":"rust"}}),
            ),
            event(
                2,
                "tool_result",
                json!({
                    "call_id":"w1",
                    "ok":true,
                    "result":{"summary":"1 result via Exa", "output":"## [Rust](https://rust-lang.org)\n\nFast and safe."}
                }),
            ),
        ];
        let tree = serde_json::to_value(build(&history, &BTreeMap::new(), &providers())).unwrap();
        let card = find_node(&tree, "collapsible", "rust").unwrap();
        assert_eq!(card["subtitle"], "1 result via Exa");
        assert_eq!(card["children"][0]["type"], "markdown");
        assert_eq!(card["children"][0]["id"], "web-search-1");
        assert!(
            card["children"][0]["content"]
                .as_str()
                .unwrap()
                .contains("## [Rust](https://rust-lang.org)")
        );
    }

    #[test]
    fn retry_requires_the_latest_failed_request_and_never_replays_tools() {
        let prompt = event(1, "user_message", json!({"content":"hello"}));
        let failure = event(2, "error", json!({"content":"model error: EOF"}));
        let mut history = vec![prompt, failure];
        assert!(retry_source(&history, 2).is_some());
        assert!(retry_source(&history, 1).is_none());
        history.push(event(3, "tool_call", Value::Null));
        history.push(event(4, "error", Value::Null));
        assert!(retry_source(&history, 2).is_none());
        assert!(retry_source(&history, 4).is_none());
    }

    #[test]
    fn intermediate_assistant_text_splits_file_rw_tool_groups_chronologically() {
        let history = vec![
            event(1, "user_message", json!({ "content": "update files" })),
            event(
                2,
                "tool_call",
                json!({ "call_id": "c1", "name": "write_file", "arguments": { "path": "a.rs", "content": "x\n" } }),
            ),
            event(
                3,
                "tool_result",
                json!({ "call_id": "c1", "ok": true, "result": { "path": "a.rs", "additions": 1, "deletions": 0 } }),
            ),
            event(
                4,
                "tool_call",
                json!({ "call_id": "c2", "name": "read_file", "arguments": { "path": "b.rs" } }),
            ),
            event(
                5,
                "tool_result",
                json!({ "call_id": "c2", "ok": true, "result": { "path": "b.rs" } }),
            ),
            event(
                6,
                "assistant_message",
                json!({ "content": "Wrote a.rs and checked b.rs, now updating c.rs." }),
            ),
            event(
                7,
                "tool_call",
                json!({ "call_id": "c3", "name": "write_file", "arguments": { "path": "c.rs", "content": "y\n" } }),
            ),
            event(
                8,
                "tool_result",
                json!({ "call_id": "c3", "ok": true, "result": { "path": "c.rs", "additions": 1, "deletions": 0 } }),
            ),
            event(9, "assistant_message", json!({ "content": "All done." })),
        ];
        let providers = ProvidersView {
            voice: Default::default(),
            state: crate::providers::fallback(),
            session_id: None,
            pinned: Vec::new(),
            engine: None,
        };
        let rendered = serde_json::to_string(&build(&history, &BTreeMap::new(), &providers)).unwrap();
        let first_edit = rendered.find(r#""title":"Edited a.rs""#);
        let first_read = rendered.find(r#""title":"b.rs""#);
        let mid_text = rendered.find("Wrote a.rs and checked b.rs, now updating c.rs.");
        let second_edit = rendered.find(r#""title":"Edited c.rs""#);
        let final_text = rendered.find("All done.");
        assert!(rendered.find("Edited 2 files").is_none());
        assert!(first_edit.is_some());
        assert!(first_edit < mid_text);
        assert!(first_read.is_some());
        assert!(first_read < mid_text);
        assert!(mid_text < second_edit);
        assert!(second_edit < final_text);
    }

    fn find_node<'a>(node: &'a Value, node_type: &str, title: &str) -> Option<&'a Value> {
        if node["type"] == node_type && node["title"] == title {
            return Some(node);
        }
        if let Some(items) = node.as_array() {
            return items
                .iter()
                .find_map(|child| find_node(child, node_type, title));
        }
        node["children"]
            .as_array()?
            .iter()
            .find_map(|child| find_node(child, node_type, title))
    }

    fn count_type(node: &Value, node_type: &str) -> usize {
        if let Some(items) = node.as_array() {
            return items
                .iter()
                .map(|child| count_type(child, node_type))
                .sum();
        }
        let own = usize::from(node["type"] == node_type);
        let children = node["children"]
            .as_array()
            .map_or(0, |items| items.iter().map(|child| count_type(child, node_type)).sum());
        own + children
    }

    fn providers() -> ProvidersView {
        ProvidersView {
            voice: Default::default(),
            state: crate::providers::fallback(),
            session_id: None,
            pinned: Vec::new(),
            engine: None,
        }
    }

    fn image_result(seq: u64, id: &str) -> SessionEvent {
        event(seq, "tool_result", json!({
            "call_id": id, "ok": true,
            "result": {"output": "metadata", "images": [{
                "id": id, "name": format!("{id}.png"), "mime_type": "image/png",
                "size_bytes": 8, "data_base64": "iVBORw0KGgo="
            }]}
        }))
    }

    #[test]
    fn grouped_image_reads_show_one_gallery_outside_the_collapsed_cards_in_call_order() {
        let history = [
            event(1, "tool_call", json!({"call_id":"a", "name":"mcp__nacho__read_file"})),
            event(2, "tool_call", json!({"call_id":"b", "name":"read_file"})),
            image_result(3, "b"),
            image_result(4, "a"),
        ];
        let tree = json!(build(&history, &BTreeMap::new(), &providers()));
        let group = find_node(&tree, "collapsible", "Read 2 files").unwrap();
        assert_eq!(group["default_open"], false);
        assert_eq!(count_type(group, "image_gallery"), 0);
        assert_eq!(count_type(&tree, "image_gallery"), 1);
        let gallery = &tree[0]["children"][0]["children"][1];
        assert_eq!(gallery["type"], "image_gallery");
        assert_eq!(gallery["images"][0]["name"], "a.png");
        assert_eq!(gallery["images"][1]["name"], "b.png");
        assert_eq!(tree.to_string().matches("iVBORw0KGgo=").count(), 2);
    }

    #[test]
    fn single_tool_images_keep_text_and_ignore_failed_or_malformed_results() {
        let call = event(1, "tool_call", json!({"call_id":"a", "name":"inspect"}));
        let render = |result| json!(build(&[call.clone(), result], &BTreeMap::new(), &providers()));
        let mut result = image_result(2, "a");
        let tree = render(result.clone());
        assert_eq!(count_type(&tree, "image_gallery"), 1);
        assert!(tree.to_string().contains("metadata"));
        result.payload["ok"] = json!(false);
        assert_eq!(count_type(&render(result.clone()), "image_gallery"), 0);
        result.payload["ok"] = json!(true);
        result.payload["result"]["images"] = json!([{}]);
        let tree = render(result);
        assert_eq!(count_type(&tree, "image_gallery"), 0);
        assert!(tree.to_string().contains("metadata"));
    }

    fn edit_events(seq: u64, id: &str, path: &str) -> Vec<SessionEvent> {
        vec![
            event(
                seq,
                "tool_call",
                json!({
                    "call_id": id,
                    "name": "edit_file",
                    "arguments": { "path": path, "old_text": "a", "new_text": "b" }
                }),
            ),
            event(
                seq + 1,
                "tool_result",
                json!({
                    "call_id": id,
                    "ok": true,
                    "result": { "path": path, "additions": 1, "deletions": 1 }
                }),
            ),
        ]
    }

    #[test]
    fn single_edit_keeps_diff_preview_collapsed_under_edited_path() {
        let mut history = vec![event(1, "user_message", json!({ "content": "edit" }))];
        history.extend(edit_events(2, "e1", "src/lib.rs"));
        history.push(event(4, "assistant_message", json!({ "content": "Done." })));
        let tree = serde_json::to_value(build(&history, &BTreeMap::new(), &providers())).unwrap();
        let card = find_node(&tree, "collapsible", "Edited src/lib.rs").unwrap();
        assert_eq!(card["default_open"], false);
        assert_eq!(count_type(card, "diff_view"), 1);
        assert_eq!(count_type(&tree, "diff_view"), 1);
        assert!(card.to_string().contains("Open file"));
    }

    #[test]
    fn multiple_edits_in_one_round_collect_into_single_collapsed_group() {
        let mut history = vec![event(1, "user_message", json!({ "content": "edit two" }))];
        history.extend(edit_events(2, "e1", "a.rs"));
        history.push(event(
            4,
            "tool_call",
            json!({ "call_id": "r1", "name": "read_file", "arguments": { "path": "b.rs" } }),
        ));
        history.push(event(
            5,
            "tool_result",
            json!({ "call_id": "r1", "ok": true, "result": { "path": "b.rs" } }),
        ));
        history.extend(edit_events(6, "e2", "c.rs"));
        history.push(event(8, "assistant_message", json!({ "content": "Done." })));
        let tree = serde_json::to_value(build(&history, &BTreeMap::new(), &providers())).unwrap();
        let group = find_node(&tree, "collapsible", "Edited 2 files").unwrap();
        assert_eq!(group["default_open"], false);
        assert_eq!(group["subtitle"], "a.rs, c.rs");
        assert!(find_node(group, "collapsible", "Edited a.rs").is_some());
        assert!(find_node(group, "collapsible", "Edited c.rs").is_some());
        assert_eq!(count_type(group, "diff_view"), 2);
        assert_eq!(count_type(&tree, "diff_view"), 2);
        assert!(find_node(&tree, "collapsible", "b.rs").is_some());
    }
}

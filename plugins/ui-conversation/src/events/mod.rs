mod activity;
pub(crate) mod attachments;
mod divider;
mod execution;
mod launched_threads;
mod mailbox;
mod model_switch;
mod patch;
pub(crate) mod subagents;
mod timestamps;
mod tool_icons;
pub(crate) mod tool_images;
mod tools;
mod turns;
mod web;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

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

pub(crate) use self::mailbox::is_wakeup as is_mailbox_wakeup;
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
    image_results: HashMap<u64, &'a SessionEvent>,
    attachment_results: HashMap<u64, attachments::Output>,
    revisions: HashMap<u64, HashMap<&'a str, &'a Value>>,
    streamed: HashMap<u64, String>,
    pub(super) results: HashMap<u64, ToolResult>,
    pub(super) duplicate_calls: HashSet<u64>,
    pub(super) duplicate_ids: HashSet<u64>,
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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum ToolActivity {
    #[default]
    None,
    Running,
    WaitingForInput,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct History {
    pub started_ms: Option<u64>,
    pub tool_activity: ToolActivity,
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
        settled: !running,
    };
    let mut nodes = render_events(events, ctx, running);
    if !files.is_empty() {
        nodes.push(changed_files(files));
    }
    let exec_targets = if running {
        events
            .iter()
            .filter(|e| e.kind == "tool_call" && !tools.duplicate_calls.contains(&e.seq))
            .filter(|e| !tools::is_bound_mcp_wrapper(e))
            .filter(|e| tools.result(e).is_none() && execution::is_exec(tool_name(e)))
            .map(|e| (event_call_id(e).to_owned(), execution::card_id(e)))
            .collect()
    } else {
        BTreeMap::new()
    };
    let (started_ms, tool_activity) = if running {
        live_turn(events, &tools)
    } else {
        (None, ToolActivity::None)
    };
    History {
        started_ms,
        tool_activity,
        nodes,
        exec_targets,
    }
}

fn live_turn(events: &[SessionEvent], tools: &ToolIndex<'_>) -> (Option<u64>, ToolActivity) {
    let mut activity = ToolActivity::None;
    let mut pending = BTreeSet::new();
    for event in events.iter().rev() {
        match event.kind.as_str() {
            "user_message" if event.payload["steer_id"].is_null() => {
                return (timestamps::time(event), activity);
            }
            "tool_pending" => {
                pending.insert(event_call_id(event));
            }
            "tool_call" if !tools.duplicate_calls.contains(&event.seq)
                && tools.result(event).is_none() =>
            {
                if pending.contains(event_call_id(event)) {
                    activity = ToolActivity::WaitingForInput;
                } else if activity == ToolActivity::None {
                    activity = ToolActivity::Running;
                }
            }
            _ => {}
        }
    }
    (None, activity)
}

fn render_events(events: &[SessionEvent], ctx: ToolRunCtx<'_>, running: bool) -> Vec<UiNode> {
    let mut state = EventRenderState {
        ctx,
        nodes: Vec::new(),
        turn_items: Vec::new(),
        pending_tools: Vec::new(),
        attachments: attachments::Outputs::default(),
        last_model: None,
    };
    let mut turns = events.chunk_by(|_, next| next.kind != "user_message").peekable();
    while let Some(turn) = turns.next() {
        state.ctx.settled = !running || turns.peek().is_some();
        state.render_turn(turn, events);
    }
    state.nodes
}

struct EventRenderState<'a> {
    ctx: ToolRunCtx<'a>,
    nodes: Vec<UiNode>,
    turn_items: Vec<turns::TurnItem<'a>>,
    pending_tools: Vec<&'a SessionEvent>,
    attachments: attachments::Outputs,
    last_model: Option<model_switch::TurnModelMeta>,
}

impl<'a> EventRenderState<'a> {
    fn render_turn(&mut self, turn: &'a [SessionEvent], events: &[SessionEvent]) {
        let terminal = turns::terminal(turn);
        let activity = activity::Activity::collect(turn);
        let mut reply_at = None;
        for event in turn {
            match event.kind.as_str() {
                "user_message" => self.apply_user_message(event),
                "compacted" | "compaction_failed" | "compaction_cancelled" => {
                    self.flush_tools();
                    let items = turns::unwrap_items(std::mem::take(&mut self.turn_items));
                    flush_assistant_turn(items, &mut self.nodes);
                    self.nodes.push(stamp(event, divider::compaction(&event.kind)));
                    reply_at = None;
                }
                "tool_call" => {
                    reply_at = None;
                    self.record_call(event);
                }
                "agent_activity" => self.record_activity(event, &activity),
                "delegated_task_updated" => self.record_status_update(event),
                "assistant_attachment" => self.attachments.record(event),
                "assistant_message" | "reasoning_summary" => {
                    self.flush_tools();
                    if let Some(summary) = turns::summary(event) {
                        self.turn_items.push(turns::TurnItem::Step {
                            event,
                            node: stamp(event, summary),
                        });
                    }
                    if event.kind == "assistant_message" {
                        let last = terminal.is_some_and(|end| end.seq == event.seq);
                        if let Some(at) =
                            self.record_response(event, last, activity.revision(event))
                        {
                            reply_at = Some(at);
                        }
                    }
                }
                "cancelled" | "empty_response" | "error" => {
                    self.record_note(event, events, &mut reply_at);
                }
                _ => {}
            }
        }
        self.flush_tools();
        let (end, reply) = match terminal.zip(reply_at) {
            Some((end, at)) => (Some(end), self.turn_items.split_off(at)),
            None => (None, Vec::new()),
        };
        let mut rendered = turns::finish(
            std::mem::take(&mut self.turn_items),
            turn,
            end,
            self.ctx.settled,
        );
        rendered.extend(turns::unwrap_items(reply));
        self.attachments = attachments::Outputs::default();
        flush_assistant_turn(rendered, &mut self.nodes);
    }

    fn record_activity(&mut self, event: &'a SessionEvent, activity: &activity::Activity) {
        if let Some(node) = activity.node(event) {
            self.flush_tools();
            self.turn_items.push(turns::TurnItem::Step {
                event,
                node: stamp(event, node),
            });
        }
    }

    fn record_status_update(&mut self, event: &'a SessionEvent) {
        if let Some(node) = self.ctx.plan.status_update(event, self.ctx.providers) {
            self.flush_tools();
            self.turn_items.push(turns::TurnItem::Pinned {
                event,
                node: stamp(event, node),
            });
        }
    }

    fn record_note(
        &mut self,
        event: &'a SessionEvent,
        events: &[SessionEvent],
        reply_at: &mut Option<usize>,
    ) {
        self.flush_tools();
        reply_at.get_or_insert(self.turn_items.len());
        let note = match event.kind.as_str() {
            "cancelled" => cancelled_note(),
            "empty_response" => empty_response_note(event),
            _ => error_note(event, retry_source(events, event.seq).is_some()),
        };
        self.turn_items.push(turns::TurnItem::Step {
            event,
            node: stamp(event, note),
        });
    }

    fn record_response(
        &mut self,
        event: &'a SessionEvent,
        last: bool,
        revision: Option<&str>,
    ) -> Option<usize> {
        if revision == Some("") {
            return None;
        }
        let text = revision.map_or_else(|| content(&event.payload), str::to_owned);
        let at = self.turn_items.len();
        self.turn_items.push(turns::TurnItem::Step {
            event,
            node: assistant_message(event, last, &self.attachments, text),
        });
        Some(at)
    }

    fn record_call(&mut self, event: &'a SessionEvent) {
        if self.ctx.tools.duplicate_calls.contains(&event.seq) {
            return;
        }
        let revised = tools::revised_call(event, self.ctx.tools);
        let effective = revised.as_ref().unwrap_or(event);
        if tools::is_bound_mcp_wrapper(effective) {
            return;
        }
        if self.ctx.plan.hidden_seqs.contains(&event.seq) {
            self.record_spawn(event);
        } else {
            self.pending_tools.push(event);
        }
    }

    fn record_spawn(&mut self, event: &'a SessionEvent) {
        let plan = self.ctx.plan;
        let card = if let Some(group) = plan.groups.get(&event.seq) {
            let expanded = plan.expanded.contains(&group.key);
            subagents::card(group, self.ctx.providers, self.ctx.now_ms, expanded)
        } else if let Some(threads) = plan.launches.get(&event.seq) {
            launched_threads::card(event, threads, self.ctx.providers, &plan.expanded)
        } else {
            return;
        };
        self.flush_tools();
        self.turn_items.push(turns::TurnItem::Pinned {
            event,
            node: stamp(event, card),
        });
    }

    fn flush_tools(&mut self) {
        if self.pending_tools.is_empty() {
            return;
        }
        flush_tool_run(&mut self.pending_tools, &self.ctx, &mut self.turn_items);
    }

    fn apply_user_message(&mut self, event: &SessionEvent) {
        if is_internal_wakeup(event) {
            return;
        }
        if mailbox::is_wakeup(event) {
            self.nodes.push(stamp(event, mailbox::render(event)));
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

fn flush_assistant_turn(items: Vec<UiNode>, out: &mut Vec<UiNode>) {
    if items.is_empty() {
        return;
    }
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
    settled: bool,
}

fn flush_tool_run<'a>(
    pending: &mut Vec<&'a SessionEvent>,
    ctx: &ToolRunCtx<'_>,
    out: &mut Vec<turns::TurnItem<'a>>,
) {
    if pending.is_empty() {
        return;
    }
    let batch = std::mem::take(pending);
    let rows = build_tool_rows(&batch, ctx);
    if rows.is_empty() {
        return;
    }
    let Some(&first) = batch.first() else {
        return;
    };
    let first_seq = first.seq;
    let node = nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(6),
            key: Some(format!("tool-run-{first_seq}")),
            hover_group: Some(format!("tool-run-{first_seq}")),
            animation: Some(nodes::slide_up()),
            ..NodeStyle::default()
        },
        rows,
    );
    out.push(turns::TurnItem::Step { event: first, node });
}

fn build_tool_rows(
    batch: &[&SessionEvent],
    ctx: &ToolRunCtx<'_>,
) -> Vec<UiNode> {
    let mut rows = Vec::new();
    let mut emitted_files = BTreeSet::new();
    let mut index = 0;
    while index < batch.len() {
        let event = batch[index];
        if web::is_web(tool_name(event)) {
            let end = web_run_end(batch, index);
            push_web_rows(&batch[index..end], ctx, &mut rows);
            index = end;
            continue;
        }
        match FileKind::of(event) {
            Some(kind) if emitted_files.insert(kind) => {
                push_file_rows(batch, ctx, kind, &mut rows);
            }
            Some(_) => {}
            None => {
                rows.push(tool_call(event, ctx.tools, ctx.settled));
                push_tool_images(&[event], ctx.tools, &mut rows);
            }
        }
        index += 1;
    }
    rows
}

fn web_run_end(batch: &[&SessionEvent], start: usize) -> usize {
    let mut end = start + 1;
    while let Some(event) = batch.get(end) {
        if !web::is_web(tool_name(event)) {
            break;
        }
        end += 1;
    }
    end
}

fn push_web_rows(run: &[&SessionEvent], ctx: &ToolRunCtx<'_>, rows: &mut Vec<UiNode>) {
    match run {
        [] => return,
        [call] => rows.push(tool_call(call, ctx.tools, ctx.settled)),
        [first, ..] => {
            let card = web::group(run, ctx.tools, ctx.settled);
            rows.push(timestamps::group(first, run.iter().copied(), card));
        }
    }
    push_tool_images(run, ctx.tools, rows);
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
    let images: Vec<_> = results.flat_map(tool_images::previews).collect();
    if !images.is_empty() {
        let gallery = tool_images::group(tools.ui_id(calls[0], "tool-imgs"), images);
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
        .filter(|event| FileKind::of(event) == Some(kind))
        .collect();
    match group.as_slice() {
        [] => return,
        [call] => rows.push(tool_call(call, ctx.tools, ctx.settled)),
        [first, ..] => {
            let card = file_group(&group, ctx.tools, kind, ctx.settled);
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
    fn collect(group: &[&SessionEvent], tools: &ToolIndex, settled: bool) -> Self {
        let mut stats = Self::default();
        for event in group {
            stats.record(event, tools, settled);
        }
        stats
    }

    fn record(&mut self, event: &SessionEvent, tools: &ToolIndex, settled: bool) {
        let result = tools.result(event);
        match result {
            None if settled && self.status != GroupStatus::Failed => {
                self.status = GroupStatus::Stopped
            }
            None if !settled && self.status == GroupStatus::Complete => {
                self.status = GroupStatus::Running
            }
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

fn file_group(
    group: &[&SessionEvent],
    tools: &ToolIndex,
    kind: FileKind,
    settled: bool,
) -> UiNode {
    let stats = FileGroupStats::collect(group, tools, settled);
    let id = group.first().map_or_else(
        || "tool-rw-group-group".to_owned(),
        |e| tools.ui_id(e, "tool-rw-group"),
    );
    let children = group.iter().map(|e| tool_call(e, tools, settled)).collect();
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

fn apply_external_tool<'a>(index: &mut ToolIndex<'a>, event: &'a SessionEvent, seq: u64) {
    if let Some(patch) = event.payload.as_object() {
        let fields = index.revisions.entry(seq).or_default();
        for (key, value) in patch {
            if key != "timestamp_ms" {
                fields.insert(key, value);
            }
        }
    }
    if let Some(text) = event.payload["output_snapshot"].as_str() {
        index.streamed.insert(seq, text.to_owned());
    } else if let Some(text) = event.payload["output_delta"].as_str() {
        index.streamed.entry(seq).or_default().push_str(text);
    }
    if event.kind == "tool_result" {
        let mut result = activity::result(&event.payload);
        if let Some(output) = index.streamed.remove(&seq)
            && result.output.is_empty()
            && event.payload.get("output").is_none()
        {
            result.output = output;
        }
        index.results.insert(seq, result);
    }
}

fn apply_native_result<'a>(index: &mut ToolIndex<'a>, event: &'a SessionEvent, seq: u64) {
    if let Ok(mut result) = ToolResult::deserialize(&event.payload["result"]) {
        result.ok = result.ok.or_else(|| event.payload["ok"].as_bool());
        if is_ok(&result) && event.payload["result"]["images"].is_array() {
            index.image_results.insert(seq, event);
        }
        index.results.insert(seq, result);
    } else {
        apply_external_tool(index, event, seq);
    }
}

fn collect_tools(events: &[SessionEvent]) -> ToolIndex<'_> {
    let mut index = ToolIndex::default();
    let mut pending = HashMap::new();
    let mut used_ids: HashSet<&str> = HashSet::new();
    for event in events {
        let id = event_call_id(event);
        let external = event.payload["source"] == "external";
        let key = (
            id,
            external.then(|| event.payload["operation_id"].as_str().unwrap_or_default()),
        );
        match event.kind.as_str() {
            "tool_call" => {
                if !id.is_empty() && pending.contains_key(&key) {
                    index.duplicate_calls.insert(event.seq);
                } else if !id.is_empty() {
                    pending.insert(key, event);
                    if !used_ids.insert(id) {
                        index.duplicate_ids.insert(event.seq);
                    }
                }
            }
            "assistant_attachment" => {
                if let Some((seq, output)) =
                    attachments::Output::match_call(event, pending.values().copied())
                {
                    index.attachment_results.insert(seq, output);
                }
            }
            "tool_update" | "tool_result" if external => {
                if let Some(call) = pending.get(&key) {
                    apply_external_tool(&mut index, event, call.seq);
                    if event.kind == "tool_result" {
                        pending.remove(&key);
                    }
                }
            }
            "tool_result" => {
                if let Some(call) = pending.remove(&key) {
                    apply_native_result(&mut index, event, call.seq);
                }
            }
            "cancelled" | "error" | "user_message" => {
                for (_, call) in std::mem::take(&mut pending) {
                    index.results.insert(
                        call.seq,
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

pub(super) fn content(payload: &Value) -> String {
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
            key: Some(format!("user-turn-{}", event.seq)),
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

pub(crate) const PREVIEW_TEXT_ID: &str = "composer-preview-text";

pub(crate) fn preview_message() -> UiNode {
    let mut row = user_bubble("preview", PREVIEW_TEXT_ID.into(), "", Vec::new());
    if let UiNode::Box { style, .. } = &mut row {
        style.key = Some(PREVIEW_TEXT_ID.into());
        style.animation = Some(nodes::slide_up());
    }
    row
}

fn user_row(text: &str, images: Vec<ImageAttachment>, event: Option<&SessionEvent>) -> UiNode {
    let id = event.map_or_else(|| "pending".to_owned(), |e| e.seq.to_string());
    let group = format!("msg-{id}");
    let row = user_bubble(&id, format!("user-{id}"), text, images);
    let actions = user_hover_actions(event, text, &group);
    nodes::boxed(
        NodeStyle {
            key: Some(format!("user-turn-{id}")),
            axis: Axis::Vertical,
            gap: Some(6),
            hover_group: Some(group),
            ..NodeStyle::default()
        },
        vec![row, actions],
    )
}

fn user_bubble(
    id: &str,
    text_id: String,
    display_text: &str,
    images: Vec<ImageAttachment>,
) -> UiNode {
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
            id: text_id,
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

fn assistant_message(
    event: &SessionEvent,
    show_actions: bool,
    files: &attachments::Outputs,
    text: String,
) -> UiNode {
    let group_id = format!("msg-{}", event.seq);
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
            key: Some(format!("reply-{}", event.seq)),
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
        && !mailbox::is_wakeup(prompt)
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
                .label("Open Agents & Models")
                .variant(ButtonVariant::Secondary)
                .payload(json!({ "tab": "agents" }))
                .build(),
        );
    }
    let (title, tone) = turns::failure(&event.payload);
    UiNode::Card {
        title: Some(title.to_owned()),
        tone,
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
mod tests;

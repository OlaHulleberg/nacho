use std::collections::{BTreeMap, BTreeSet};
#[cfg(not(target_os = "wasi"))]
use std::sync::atomic::{AtomicBool, Ordering};

use nacho_contracts::orchestration::{TaskView, WorkState};
use nacho_contracts::services;
use nacho_contracts::session::SessionEvent;
use nacho_contracts::storage::{KvGetReq, KvGetRes, KvPutReq};
use nacho_contracts::timer::{CancelTimerReq, ScheduleTimerReq};
use nacho_contracts::topics;
use nacho_contracts::ui::{
    Align, Axis, BorderSide, Justify, NodeColors, NodeStyle, OverflowMode, PositionSpec,
    SurfaceBg, TextSize, UiNode, UiSlotUpdatedEvent, UiTone,
};
use serde_json::{Value, json};

use super::ToolIndex;
use super::tools::{is_ok, tool_name};
use crate::host::{Host, HostError, call_json, call_void};
use crate::manifest::{ID, SERVICE};
use crate::nodes;
use crate::providers::ProvidersView;
use crate::render;
use crate::state;

const TIMER_ID: &str = "ui-conversation:subagents-tick";
const EXPANDED_KEY: &str = "subagents_expanded";
const TICK_DELAY_MS: u64 = 1000;
const ICON_SIZE: u16 = 22;
const ICON_OFFSET: i16 = 14;
const ROW_ICON_SIZE: u16 = 24;
const MAX_ICONS: usize = 3;
const BLUE: &str = "#3B82F6";
const GREEN: &str = "#22C55E";
const RED: &str = "#EF4444";
const MUTED: &str = "#8E8E93";

#[cfg(not(target_os = "wasi"))]
static TIMER_ARMED: AtomicBool = AtomicBool::new(false);
#[cfg(target_os = "wasi")]
const TIMER_STATE: nacho_sdk::ephemeral::Ephemeral =
    nacho_sdk::ephemeral::Ephemeral("ui_conversation_subagents");
#[cfg(target_os = "wasi")]
const TIMER_ARMED_KEY: &str = "timer_armed";

pub(crate) struct GroupPlan {
    pub(crate) groups: Vec<SubagentGroup>,
    pub(crate) first_seq: BTreeMap<u64, usize>,
    pub(crate) hidden_seqs: BTreeSet<u64>,
    pub(crate) expanded: BTreeSet<String>,
}

pub(crate) struct SubagentGroup {
    pub(crate) key: String,
    pub(crate) tasks: Vec<TaskView>,
}

struct Candidate {
    seq: u64,
    session_id: String,
    task: TaskView,
}

#[derive(Default)]
struct TurnBucket {
    candidates: Vec<Candidate>,
    capability_seqs: Vec<u64>,
}

impl GroupPlan {
    pub(crate) fn build(
        events: &[SessionEvent],
        tasks: &[TaskView],
        tools: &ToolIndex,
        expanded: &BTreeSet<String>,
    ) -> Self {
        let by_id = build_task_map(events, tasks);
        let by_turn = collect_candidates(events, tools, &by_id);
        let mut plan = Self {
            groups: Vec::new(),
            first_seq: BTreeMap::new(),
            hidden_seqs: BTreeSet::new(),
            expanded: expanded.clone(),
        };
        for (_, bucket) in by_turn {
            plan.push_group(bucket);
        }
        plan
    }

    fn push_group(&mut self, bucket: TurnBucket) {
        let Some(first) = bucket.candidates.first() else {
            return;
        };
        let first_seq = first.seq;
        let key = format!("subagents-group-{}-{first_seq}", first.session_id);
        let mut seen = BTreeSet::new();
        let mut tasks = Vec::new();
        for candidate in bucket.candidates {
            self.hidden_seqs.insert(candidate.seq);
            if seen.insert(candidate.task.task_id.clone()) {
                tasks.push(candidate.task);
            }
        }
        if tasks.is_empty() {
            return;
        }
        for seq in bucket.capability_seqs {
            self.hidden_seqs.insert(seq);
        }
        let index = self.groups.len();
        self.first_seq.insert(first_seq, index);
        self.groups.push(SubagentGroup { key, tasks });
    }
}

fn build_task_map(events: &[SessionEvent], tasks: &[TaskView]) -> BTreeMap<String, TaskView> {
    let mut by_id: BTreeMap<String, TaskView> = tasks
        .iter()
        .map(|task| (task.task_id.clone(), task.clone()))
        .collect();
    for event in events {
        if event.kind != "delegated_task_updated" {
            continue;
        }
        let Ok(view) = serde_json::from_value::<TaskView>(event.payload.clone()) else {
            continue;
        };
        if view.task_id.trim().is_empty() {
            continue;
        }
        match by_id.get(&view.task_id) {
            Some(existing) if existing.revision >= view.revision => {}
            _ => {
                by_id.insert(view.task_id.clone(), view);
            }
        }
    }
    by_id
}

fn collect_candidates(
    events: &[SessionEvent],
    tools: &ToolIndex,
    by_id: &BTreeMap<String, TaskView>,
) -> BTreeMap<usize, TurnBucket> {
    let mut by_turn: BTreeMap<usize, TurnBucket> = BTreeMap::new();
    let mut turn = 0_usize;
    for event in events {
        match event.kind.as_str() {
            "user_message" => {
                turn += 1;
                continue;
            }
            "tool_call" => {}
            _ => continue,
        }
        if tools.duplicate_calls.contains(&event.seq) {
            continue;
        }
        let name = tool_name(event);
        if is_capabilities_tool(&name) {
            if tools.result(event).is_some_and(is_ok) {
                by_turn.entry(turn).or_default().capability_seqs.push(event.seq);
            }
            continue;
        }
        if !is_delegate_tool(&name) {
            continue;
        }
        if let Some(candidate) = resolve_candidate(event, tools, by_id) {
            by_turn.entry(turn).or_default().candidates.push(candidate);
        }
    }
    by_turn
}

fn resolve_candidate(
    event: &SessionEvent,
    tools: &ToolIndex,
    by_id: &BTreeMap<String, TaskView>,
) -> Option<Candidate> {
    let result = tools.result(event)?;
    if !is_ok(result) {
        return None;
    }
    let task_id = decode_task_id(&result.output)?;
    let task = by_id
        .get(&task_id)
        .cloned()
        .or_else(|| decode_fallback_task(&result.output))?;
    Some(Candidate {
        seq: event.seq,
        session_id: event.session_id.clone(),
        task,
    })
}

fn decode_task_id(output: &str) -> Option<String> {
    let value: Value = serde_json::from_str(output.trim()).ok()?;
    value
        .pointer("/task/task_id")
        .and_then(Value::as_str)
        .or_else(|| value.get("task_id").and_then(Value::as_str))
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
}

fn decode_fallback_task(output: &str) -> Option<TaskView> {
    let value: Value = serde_json::from_str(output.trim()).ok()?;
    let raw = value.get("task")?;
    let task_id = raw.get("task_id").and_then(Value::as_str)?.trim();
    let child_session_id = raw.get("child_session_id").and_then(Value::as_str)?.trim();
    if task_id.is_empty() || child_session_id.is_empty() {
        return None;
    }
    let work_state: WorkState = serde_json::from_value(raw.get("work_state")?.clone()).ok()?;
    Some(TaskView {
        task_id: task_id.to_owned(),
        parent_session_id: raw
            .get("parent_session_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        child_session_id: child_session_id.to_owned(),
        title: raw
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        work_state,
        provider_id: raw.get("provider_id").and_then(Value::as_str).map(str::to_owned),
        model: raw.get("model").and_then(Value::as_str).map(str::to_owned),
        reasoning_effort: raw
            .get("reasoning_effort")
            .and_then(|v| serde_json::from_value(v.clone()).ok()),
        summary: raw.get("summary").and_then(Value::as_str).map(str::to_owned),
        error: raw.get("error").and_then(Value::as_str).map(str::to_owned),
        started_at_ms: raw.get("started_at_ms").and_then(Value::as_u64),
        finished_at_ms: raw.get("finished_at_ms").and_then(Value::as_u64),
        revision: raw.get("updated_seq").and_then(Value::as_u64).unwrap_or(0),
    })
}

fn is_delegate_tool(name: &str) -> bool {
    name == "delegate_task"
        || name.ends_with("__delegate_task")
        || name.ends_with(":delegate_task")
}

fn is_capabilities_tool(name: &str) -> bool {
    name == "orchestrator_capabilities"
        || name.ends_with("__orchestrator_capabilities")
        || name.ends_with(":orchestrator_capabilities")
}

struct GroupStats {
    total: usize,
    working: usize,
    done: usize,
    failed: usize,
    cancelled: usize,
}

impl GroupStats {
    fn from_tasks(tasks: &[TaskView]) -> Self {
        let mut stats = Self {
            total: tasks.len(),
            working: 0,
            done: 0,
            failed: 0,
            cancelled: 0,
        };
        for task in tasks {
            match task.work_state {
                WorkState::Working | WorkState::WaitingForChildren => stats.working += 1,
                WorkState::ResultAvailable => stats.done += 1,
                WorkState::Failed => stats.failed += 1,
                WorkState::Cancelled => stats.cancelled += 1,
            }
        }
        stats
    }

    fn subtitle(&self) -> String {
        let mut parts = Vec::new();
        if self.working > 0 {
            parts.push(format!("{} working", self.working));
        }
        if self.done > 0 {
            parts.push(format!("{} done", self.done));
        }
        if self.failed > 0 {
            parts.push(format!("{} failed", self.failed));
        }
        if self.cancelled > 0 {
            parts.push(format!("{} cancelled", self.cancelled));
        }
        if parts.is_empty() {
            "0 done".to_owned()
        } else {
            parts.join(" · ")
        }
    }

    fn subtitle_tone(&self) -> (UiTone, Option<String>) {
        if self.working > 0 {
            (UiTone::Accent, Some(BLUE.to_owned()))
        } else if self.failed > 0 {
            (UiTone::Danger, None)
        } else if self.done > 0 && self.cancelled == 0 {
            (UiTone::Success, None)
        } else {
            (UiTone::Muted, None)
        }
    }
}

pub(crate) fn card(
    group: &SubagentGroup,
    providers: &ProvidersView,
    now_ms: u64,
    expanded: bool,
) -> UiNode {
    let mut children = vec![header_row(group, providers, now_ms, expanded)];
    if expanded {
        let rows = group
            .tasks
            .iter()
            .map(|task| subagent_row(task, providers, now_ms))
            .collect();
        children.push(nodes::boxed(
            NodeStyle {
                axis: Axis::Vertical,
                gap: Some(2),
                padding_x: Some(6),
                padding_y: Some(6),
                radius: Some(10),
                bg: Some(SurfaceBg::Card),
                border: Some(BorderSide::All),
                ..NodeStyle::default()
            },
            rows,
        ));
    }
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            key: Some(format!("{}-card", group.key)),
            gap: Some(6),
            padding_y: Some(2),
            ..NodeStyle::default()
        },
        children,
    )
}

fn header_row(
    group: &SubagentGroup,
    providers: &ProvidersView,
    now_ms: u64,
    expanded: bool,
) -> UiNode {
    let stats = GroupStats::from_tasks(&group.tasks);
    let title = if stats.total == 1 {
        "1 subagent".to_owned()
    } else {
        format!("{} subagents", stats.total)
    };
    let middle = nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(2),
            ..NodeStyle::default()
        },
        vec![
            nodes::bold(title, TextSize::Sm, UiTone::Default),
            subtitle_node(&stats),
        ],
    );
    let left = nodes::row(
        10,
        vec![icon_cluster(&group.tasks, providers), middle],
    );
    let mut right_children = Vec::new();
    if let Some(duration) = group_duration_ms(&group.tasks, now_ms) {
        right_children.push(muted_mono(format_duration(duration)));
    }
    right_children.push(nodes::icon(
        if expanded { "chevron-up" } else { "chevron-down" },
        14,
        UiTone::Muted,
    ));
    UiNode::Clickable {
        id: group.key.clone(),
        style: NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            justify: Some(Justify::Between),
            gap: Some(10),
            padding_x: Some(4),
            padding_y: Some(6),
            radius: Some(8),
            ..NodeStyle::default()
        },
        active: false,
        service: SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "toggle_subagents_group".to_owned(),
        payload: json!({ "key": &group.key }),
        children: vec![left, nodes::row(8, right_children)],
        context_menu: Vec::new(),
    }
}

fn subtitle_node(stats: &GroupStats) -> UiNode {
    let (tone, color) = stats.subtitle_tone();
    UiNode::RichText {
        value: stats.subtitle(),
        size: TextSize::Xs,
        tone,
        bold: false,
        mono: false,
        truncate: false,
        color,
        size_px: None,
        weight: None,
    }
}

fn icon_cluster(tasks: &[TaskView], providers: &ProvidersView) -> UiNode {
    let shown: Vec<&TaskView> = tasks.iter().take(MAX_ICONS).collect();
    let mut children = Vec::new();
    for (index, task) in shown.iter().enumerate() {
        let offset = i16::try_from(index).unwrap_or(0).saturating_mul(ICON_OFFSET);
        let icon = provider_icon(providers, task.provider_id.as_deref());
        children.push(icon_tile(&icon, offset, index));
    }
    let count = u16::try_from(shown.len()).unwrap_or(0);
    let step = u16::try_from(ICON_OFFSET).unwrap_or(14);
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            width: Some(ICON_SIZE.saturating_add(step.saturating_mul(count.saturating_sub(1)))),
            height: Some(ICON_SIZE),
            position: Some(PositionSpec::Relative),
            overflow: Some(OverflowMode::Visible),
            ..NodeStyle::default()
        },
        children,
    )
}

fn icon_tile(icon: &str, offset: i16, index: usize) -> UiNode {
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            width: Some(ICON_SIZE),
            height: Some(ICON_SIZE),
            align: Some(Align::Center),
            justify: Some(Justify::Center),
            radius: Some(ICON_SIZE / 2),
            bg: Some(SurfaceBg::Panel),
            border: Some(BorderSide::All),
            position: Some(PositionSpec::Absolute {
                top: Some(0),
                left: Some(offset),
                right: None,
                bottom: None,
            }),
            z_index: Some(u16::try_from(index).unwrap_or(0)),
            ..NodeStyle::default()
        },
        vec![nodes::icon(icon, 13, UiTone::Default)],
    )
}

pub(crate) fn provider_icon(providers: &ProvidersView, provider_id: Option<&str>) -> String {
    let Some(id) = provider_id.map(str::trim).filter(|id| !id.is_empty()) else {
        return "bot".to_owned();
    };
    let normalized = id.replace(':', "_");
    let matched = providers.state.providers.iter().find(|provider| {
        provider.id == id
            || provider.protocol == id
            || provider.id == normalized
            || provider.protocol == normalized
    });
    matched
        .and_then(|provider| {
            provider
                .icon
                .as_deref()
                .map(str::trim)
                .filter(|icon| !icon.is_empty())
                .or_else(|| {
                    (provider.service != services::ACP_REMOTE)
                        .then(|| providers.engine.as_ref().map(|engine| engine.icon.as_str()))
                        .flatten()
                })
        })
        .unwrap_or("bot")
        .to_owned()
}

fn subagent_row(task: &TaskView, providers: &ProvidersView, now_ms: u64) -> UiNode {
    let icon = provider_icon(providers, task.provider_id.as_deref());
    let left = row_icon_badge(&icon, state_color(task.work_state));
    let (title, tone) = task_title(task);
    let middle = nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(2),
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        vec![bold_truncated(title, tone), preview_node(task)],
    );
    let mut right_children = Vec::new();
    if let Some(duration) = task_duration_ms(task, now_ms) {
        right_children.push(muted_mono(format_duration(duration)));
    }
    right_children.push(nodes::icon("chevron-right", 13, UiTone::Muted));
    UiNode::Clickable {
        id: format!("subagent-row-{}", task.task_id),
        style: NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            justify: Some(Justify::Between),
            gap: Some(10),
            padding_x: Some(8),
            padding_y: Some(8),
            radius: Some(8),
            key: Some(format!("subagent-row-key-{}", task.task_id)),
            ..NodeStyle::default()
        },
        active: false,
        service: "service.ui.shell".to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "select_session".to_owned(),
        payload: json!({ "session_id": &task.child_session_id }),
        children: vec![left, middle, nodes::row(6, right_children)],
        context_menu: Vec::new(),
    }
}

fn row_icon_badge(icon: &str, dot_color: &str) -> UiNode {
    let circle = nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            width: Some(ROW_ICON_SIZE),
            height: Some(ROW_ICON_SIZE),
            align: Some(Align::Center),
            justify: Some(Justify::Center),
            radius: Some(ROW_ICON_SIZE / 2),
            bg: Some(SurfaceBg::Panel),
            border: Some(BorderSide::All),
            ..NodeStyle::default()
        },
        vec![nodes::icon(icon, 14, UiTone::Default)],
    );
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            width: Some(ROW_ICON_SIZE),
            height: Some(ROW_ICON_SIZE),
            position: Some(PositionSpec::Relative),
            overflow: Some(OverflowMode::Visible),
            ..NodeStyle::default()
        },
        vec![circle, status_dot(dot_color)],
    )
}

fn task_title(task: &TaskView) -> (String, UiTone) {
    let raw = task.title.trim();
    if raw.is_empty() {
        ("Subagent".to_owned(), UiTone::Muted)
    } else {
        (sanitize_single_line(raw, 64), UiTone::Default)
    }
}

fn status_dot(color: &str) -> UiNode {
    nodes::boxed(
        NodeStyle {
            width: Some(8),
            height: Some(8),
            radius: Some(4),
            border: Some(BorderSide::All),
            position: Some(PositionSpec::Absolute {
                top: None,
                left: None,
                right: Some(-1),
                bottom: Some(-1),
            }),
            z_index: Some(2),
            colors: Some(NodeColors {
                bg: Some(color.to_owned()),
                ..NodeColors::default()
            }),
            ..NodeStyle::default()
        },
        Vec::new(),
    )
}

fn state_color(state: WorkState) -> &'static str {
    match state {
        WorkState::Working | WorkState::WaitingForChildren => BLUE,
        WorkState::ResultAvailable => GREEN,
        WorkState::Failed => RED,
        WorkState::Cancelled => MUTED,
    }
}

fn preview_node(task: &TaskView) -> UiNode {
    let text = if is_active_state(task.work_state) {
        "Running".to_owned()
    } else {
        settled_preview(task)
    };
    UiNode::RichText {
        value: sanitize_single_line(&text, 120),
        size: TextSize::Xs,
        tone: UiTone::Muted,
        bold: false,
        mono: false,
        truncate: true,
        color: None,
        size_px: None,
        weight: None,
    }
}

fn settled_preview(task: &TaskView) -> String {
    let raw = match task.work_state {
        WorkState::Failed => task.error.as_deref().or(task.summary.as_deref()),
        _ => task.summary.as_deref().or(task.error.as_deref()),
    };
    match raw.map(str::trim).filter(|text| !text.is_empty()) {
        Some(text) => text.to_owned(),
        None => state_label(task.work_state).to_owned(),
    }
}

fn state_label(state: WorkState) -> &'static str {
    match state {
        WorkState::Working | WorkState::WaitingForChildren => "Running",
        WorkState::ResultAvailable => "Done",
        WorkState::Failed => "Failed",
        WorkState::Cancelled => "Cancelled",
    }
}

fn sanitize_single_line(text: &str, max_chars: usize) -> String {
    let cleaned: String = text
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    let single = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if single.chars().count() <= max_chars {
        return single;
    }
    let prefix: String = single.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{prefix}…")
}

fn bold_truncated(value: String, tone: UiTone) -> UiNode {
    UiNode::RichText {
        value,
        size: TextSize::Sm,
        tone,
        bold: true,
        mono: false,
        truncate: true,
        color: None,
        size_px: None,
        weight: None,
    }
}

fn muted_mono(value: String) -> UiNode {
    UiNode::RichText {
        value,
        size: TextSize::Xs,
        tone: UiTone::Muted,
        bold: false,
        mono: true,
        truncate: false,
        color: None,
        size_px: None,
        weight: None,
    }
}

pub(crate) fn format_duration(ms: u64) -> String {
    let total = ms / 1000;
    if total < 60 {
        return format!("{total}s");
    }
    let minutes = total / 60;
    let seconds = total % 60;
    if minutes < 60 {
        return format!("{minutes}m {seconds:02}s");
    }
    format!("{}h {:02}m", minutes / 60, minutes % 60)
}

fn group_duration_ms(tasks: &[TaskView], now_ms: u64) -> Option<u64> {
    let start = tasks.iter().filter_map(|task| task.started_at_ms).min()?;
    let active = tasks.iter().any(|task| is_active_state(task.work_state));
    let end = if active {
        now_ms.max(start)
    } else {
        tasks.iter().filter_map(|task| task.finished_at_ms).max()?
    };
    Some(end.saturating_sub(start))
}

fn task_duration_ms(task: &TaskView, now_ms: u64) -> Option<u64> {
    let start = task.started_at_ms?;
    if is_active_state(task.work_state) {
        Some(now_ms.saturating_sub(start))
    } else {
        task.finished_at_ms
            .map(|finished| finished.saturating_sub(start))
    }
}

pub(crate) fn is_active_state(state: WorkState) -> bool {
    matches!(
        state,
        WorkState::Working | WorkState::WaitingForChildren
    )
}

pub(crate) fn any_active(tasks: &[TaskView]) -> bool {
    tasks.iter().any(|task| is_active_state(task.work_state))
}

pub(crate) async fn load_expanded<H: Host>(host: &H) -> BTreeSet<String> {
    let req = KvGetReq {
        namespace: state::NAMESPACE.to_owned(),
        key: EXPANDED_KEY.to_owned(),
    };
    call_json::<_, _, KvGetRes>(host, services::STORAGE, "kv_get", &req)
        .await
        .ok()
        .and_then(|res| res.value)
        .and_then(|value| serde_json::from_value::<BTreeSet<String>>(value).ok())
        .unwrap_or_default()
}

pub(crate) async fn toggle_expanded_persisted<H: Host>(
    host: &H,
    key: &str,
) -> Result<bool, HostError> {
    let mut expanded = load_expanded(host).await;
    let open = if expanded.remove(key) {
        false
    } else {
        expanded.insert(key.to_owned());
        true
    };
    let req = KvPutReq {
        namespace: state::NAMESPACE.to_owned(),
        key: EXPANDED_KEY.to_owned(),
        value: json!(expanded),
    };
    call_void(host, services::STORAGE, "kv_put", &req).await?;
    Ok(open)
}

fn hash_bytes(hash: u64, bytes: &[u8]) -> u64 {
    let mut next = hash;
    for &byte in bytes {
        next ^= u64::from(byte);
        next = next.wrapping_mul(0x0100_0000_01b3);
    }
    next
}

pub(crate) fn state_fingerprint(tasks: &[TaskView], expanded: &BTreeSet<String>) -> u64 {
    let bytes = serde_json::to_vec(tasks).unwrap_or_default();
    let mut hash = hash_bytes(0xcbf2_9ce4_8422_2325, &bytes);
    for key in expanded {
        hash = hash_bytes(hash, key.as_bytes());
        hash = hash_bytes(hash, b"|");
    }
    hash
}

pub(crate) fn cache_fingerprint(
    tasks: &[TaskView],
    expanded: &BTreeSet<String>,
    now_ms: u64,
) -> u64 {
    let mut hash = state_fingerprint(tasks, expanded);
    if any_active(tasks) {
        hash = hash_bytes(hash, &(now_ms / 1000).to_le_bytes());
    }
    hash
}

pub(crate) fn now_ms() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |dur| u64::try_from(dur.as_millis()).unwrap_or(u64::MAX))
}

fn mark_timer_armed() {
    #[cfg(not(target_os = "wasi"))]
    TIMER_ARMED.store(true, Ordering::Relaxed);
    #[cfg(target_os = "wasi")]
    let _ = TIMER_STATE.put(TIMER_ARMED_KEY, true);
}

fn take_timer_armed() -> bool {
    #[cfg(not(target_os = "wasi"))]
    {
        TIMER_ARMED.swap(false, Ordering::Relaxed)
    }
    #[cfg(target_os = "wasi")]
    {
        let armed = matches!(TIMER_STATE.get::<bool>(TIMER_ARMED_KEY), Ok(Some(true)));
        if armed {
            let _ = TIMER_STATE.remove(TIMER_ARMED_KEY);
        }
        armed
    }
}

pub(crate) async fn sync_timer<H: Host>(
    host: &H,
    active: bool,
    session_id: Option<&str>,
) {
    if active {
        let payload = UiSlotUpdatedEvent {
            plugin_id: Some(ID.to_owned()),
            surface_id: Some(render::SURFACE_ID.to_owned()),
            slot_id: Some("center_stage".to_owned()),
            session_id: session_id.map(str::to_owned),
            kind: Some("subagents_tick".to_owned()),
        };
        let request = ScheduleTimerReq {
            timer_id: Some(TIMER_ID.to_owned()),
            delay_ms: TICK_DELAY_MS,
            topic: topics::UI_SLOT_UPDATED.to_owned(),
            payload: json!(payload),
            owner_plugin_id: ID.to_owned(),
        };
        if call_void(host, services::TIMER, "schedule", &request)
            .await
            .is_ok()
        {
            mark_timer_armed();
        }
        return;
    }
    if take_timer_armed() {
        cancel_timer(host).await;
    }
}

pub(crate) async fn stop_timer<H: Host>(host: &H) {
    #[cfg(target_os = "wasi")]
    {
        let _ = TIMER_STATE.remove(TIMER_ARMED_KEY);
        cancel_timer(host).await;
    }
    #[cfg(not(target_os = "wasi"))]
    if take_timer_armed() {
        cancel_timer(host).await;
    }
}

async fn cancel_timer<H: Host>(host: &H) {
    let request = CancelTimerReq {
        timer_id: TIMER_ID.to_owned(),
    };
    let _ = call_void(host, services::TIMER, "cancel", &request).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(seq: u64, kind: &str, payload: Value) -> SessionEvent {
        SessionEvent {
            seq,
            session_id: "parent".to_owned(),
            kind: kind.to_owned(),
            payload,
        }
    }

    fn task(
        id: &str,
        child: &str,
        state: WorkState,
        started: u64,
        finished: Option<u64>,
    ) -> TaskView {
        TaskView {
            task_id: id.to_owned(),
            parent_session_id: "parent".to_owned(),
            child_session_id: child.to_owned(),
            title: format!("Task {id}"),
            work_state: state,
            provider_id: None,
            model: None,
            reasoning_effort: None,
            summary: Some("Summary".to_owned()),
            error: None,
            started_at_ms: Some(started),
            finished_at_ms: finished,
            revision: 1,
        }
    }

    fn delegate_call(seq: u64, call_id: &str, title: &str) -> SessionEvent {
        event(
            seq,
            "tool_call",
            json!({
                "call_id": call_id,
                "name": "delegate_task",
                "arguments": { "title": title, "task": "Do work" }
            }),
        )
    }

    fn delegate_result(seq: u64, call_id: &str, task_id: &str) -> SessionEvent {
        event(
            seq,
            "tool_result",
            json!({
                "call_id": call_id,
                "ok": true,
                "result": {
                    "ok": true,
                    "summary": format!("Delegated {task_id}"),
                    "output": serde_json::to_string(&json!({
                        "task": { "task_id": task_id, "child_session_id": "child" }
                    })).unwrap_or_default()
                }
            }),
        )
    }

    fn providers() -> ProvidersView {
        ProvidersView {
            state: crate::providers::fallback(),
            session_id: None,
            pinned: Vec::new(),
            engine: None,
        }
    }

    #[test]
    fn groups_delegates_per_turn_with_overlap_and_suppressed_updates() {
        let events = vec![
            event(1, "user_message", json!({ "content": "go" })),
            delegate_call(2, "c1", "A"),
            delegate_result(3, "c1", "t1"),
            event(4, "delegated_task_updated", json!({ "task_id": "t1" })),
            delegate_call(5, "c2", "B"),
            delegate_result(6, "c2", "t2"),
            delegate_call(7, "c3", "C"),
            delegate_result(8, "c3", "t3"),
            event(9, "assistant_message", json!({ "content": "done" })),
        ];
        let tasks = vec![
            task("t1", "sub-1", WorkState::ResultAvailable, 1_000_000, Some(1_060_000)),
            task("t2", "sub-2", WorkState::Working, 1_020_000, None),
            task("t3", "sub-3", WorkState::Failed, 1_010_000, Some(1_070_000)),
        ];
        let nodes = crate::events::build_with_subagents(
            &events,
            &BTreeMap::new(),
            &providers(),
            crate::events::SubagentsInput {
                tasks: &tasks,
                expanded: &BTreeSet::new(),
                now_ms: 1_070_000,
            },
        );
        let tree = json!(nodes).to_string();
        assert!(tree.contains("3 subagents"));
        assert!(tree.contains("1 working · 1 done · 1 failed"));
        assert!(tree.contains("1m 10s"));
        assert!(!tree.contains("2m 50s"));
        assert!(!tree.contains("delegated_task_updated"));
        assert_eq!(tree.matches("subagents-group-parent-2").count(), 3);
        assert!(!tree.contains("tool-c1"));
    }

    #[test]
    fn collapsed_default_toggles_to_clickable_child_rows() {
        let events = vec![
            event(1, "user_message", json!({ "content": "go" })),
            delegate_call(2, "c1", "A"),
            delegate_result(3, "c1", "t1"),
        ];
        let tasks = vec![task(
            "t1",
            "child-1",
            WorkState::Working,
            1_000,
            None,
        )];
        let key = "subagents-group-parent-2";
        let collapsed_set = BTreeSet::new();
        let collapsed = json!(crate::events::build_with_subagents(
            &events,
            &BTreeMap::new(),
            &providers(),
            crate::events::SubagentsInput {
                tasks: &tasks,
                expanded: &collapsed_set,
                now_ms: 61_000,
            },
        ))
        .to_string();
        assert!(!collapsed.contains("subagent-row-t1"));
        assert!(collapsed.contains("chevron-down"));
        let mut expanded_set = BTreeSet::new();
        expanded_set.insert(key.to_owned());
        let expanded = json!(crate::events::build_with_subagents(
            &events,
            &BTreeMap::new(),
            &providers(),
            crate::events::SubagentsInput {
                tasks: &tasks,
                expanded: &expanded_set,
                now_ms: 61_000,
            },
        ))
        .to_string();
        assert!(expanded.contains("subagent-row-t1"));
        assert!(expanded.contains("\"action_id\":\"select_session\""));
        assert!(expanded.contains("\"session_id\":\"child-1\""));
        assert!(expanded.contains("chevron-up"));
    }

    #[test]
    fn rejected_delegate_without_task_stays_error_disclosure() {
        let events = vec![
            event(1, "user_message", json!({ "content": "go" })),
            delegate_call(2, "c-fail", "A"),
            event(
                3,
                "tool_result",
                json!({
                    "call_id": "c-fail",
                    "ok": false,
                    "result": { "ok": false, "summary": "missing task", "output": "missing task" }
                }),
            ),
        ];
        let nodes = crate::events::build_with_subagents(
            &events,
            &BTreeMap::new(),
            &providers(),
            crate::events::SubagentsInput {
                tasks: &[],
                expanded: &BTreeSet::new(),
                now_ms: 10_000,
            },
        );
        let tree = json!(nodes).to_string();
        assert!(tree.contains("tool-c-fail"));
        assert!(tree.contains("\"tone\":\"danger\""));
        assert!(tree.contains("missing task"));
        assert!(!tree.contains("subagents-group"));
    }

    fn repeated_call_id_session_events() -> Vec<SessionEvent> {
        vec![
            event(1, "user_message", json!({ "content": "first turn" })),
            event(
                2,
                "tool_call",
                json!({ "call_id": "mcp-1", "name": "run_command", "arguments": { "command": "ls" } }),
            ),
            event(
                3,
                "tool_result",
                json!({ "call_id": "mcp-1", "ok": true, "result": { "ok": true, "output": "ok" } }),
            ),
            event(
                4,
                "tool_call",
                json!({ "call_id": "mcp-2", "name": "run_command", "arguments": { "command": "pwd" } }),
            ),
            event(
                5,
                "tool_result",
                json!({ "call_id": "mcp-2", "ok": true, "result": { "ok": true, "output": "/tmp" } }),
            ),
            event(6, "assistant_message", json!({ "content": "checked" })),
            event(7, "user_message", json!({ "content": "try now" })),
            event(
                8,
                "tool_call",
                json!({ "call_id": "mcp-1", "name": "orchestrator_capabilities", "arguments": {} }),
            ),
            event(
                9,
                "tool_result",
                json!({ "call_id": "mcp-1", "ok": true, "result": { "ok": true, "output": "{}" } }),
            ),
            delegate_call(10, "mcp-2", "ASCII Cat"),
            delegate_result(11, "mcp-2", "t-cat"),
            delegate_call(12, "mcp-3", "ASCII Dragon"),
            delegate_result(13, "mcp-3", "t-dragon"),
            event(14, "assistant_message", json!({ "content": "Running both subagents" })),
            event(
                15,
                "user_message",
                json!({ "content": "[Delegated Subagent Results]\n- ASCII Cat (t-cat, completed): done" }),
            ),
            event(16, "assistant_message", json!({ "content": "Cat finished!" })),
        ]
    }

    #[test]
    fn groups_subagents_when_mcp_call_ids_repeat_across_turns_and_hides_wakeups() {
        let events = repeated_call_id_session_events();
        let tasks = vec![
            task("t-cat", "sub-cat", WorkState::ResultAvailable, 1_000, Some(31_000)),
            task("t-dragon", "sub-dragon", WorkState::ResultAvailable, 1_000, Some(61_000)),
        ];
        let nodes = crate::events::build_with_subagents(
            &events,
            &BTreeMap::new(),
            &providers(),
            crate::events::SubagentsInput {
                tasks: &tasks,
                expanded: &BTreeSet::new(),
                now_ms: 61_000,
            },
        );
        let tree = json!(nodes).to_string();
        assert!(tree.contains("2 subagents"));
        assert!(tree.contains("\"2 done\""));
        assert!(!tree.contains("0 working"));
        assert!(!tree.contains("Inspect capabilities"));
        assert!(!tree.contains("[Delegated Subagent Results]"));
        assert!(tree.contains("Cat finished!"));
        assert!(tree.contains("Run ls"));
        assert!(tree.contains("Run pwd"));
    }

    #[test]
    fn falls_back_to_embedded_task_payload_when_task_views_are_empty() {
        let events = vec![
            event(1, "user_message", json!({ "content": "spawn" })),
            delegate_call(2, "mcp-2", "ASCII Space"),
            event(
                3,
                "tool_result",
                json!({
                    "call_id": "mcp-2",
                    "ok": true,
                    "result": {
                        "ok": true,
                        "summary": "Delegated t-fail",
                        "output": serde_json::to_string(&json!({
                            "task": {
                                "task_id": "t-fail",
                                "parent_session_id": "parent",
                                "child_session_id": "sub-fail",
                                "title": "ASCII Space",
                                "work_state": "failed",
                                "error": "Unknown provider"
                            }
                        })).unwrap_or_default()
                    }
                }),
            ),
        ];
        let nodes = crate::events::build_with_subagents(
            &events,
            &BTreeMap::new(),
            &providers(),
            crate::events::SubagentsInput {
                tasks: &[],
                expanded: &BTreeSet::new(),
                now_ms: 10_000,
            },
        );
        let tree = json!(nodes).to_string();
        assert!(tree.contains("1 subagent"));
        assert!(tree.contains("1 failed"));
    }
}

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use nacho_contracts::orchestration::{
    DelegatedTask, ListTaskViewsReq, ListTaskViewsRes, TaskView, WorkState,
};
use nacho_contracts::services;
use nacho_contracts::session::{SessionKind, SessionMeta};
use nacho_contracts::storage::{KvListReq, KvListRes};
use nacho_contracts::tools::{TurnStatusReq, TurnStatusRes};
use nacho_contracts::ui::{
    Align, Axis, ButtonVariant, DropdownItem, MenuDivider, NodeColors, NodeStyle, SurfaceBg,
    TextSize, UiNode, UiTone,
};
use serde_json::{Value, json};

use crate::agents::AgentIcons;
use crate::clock;
use crate::host::{Host, call_json, service_unavailable};
use crate::manifest::{ID, SERVICE};
use crate::nodes::{self, Action};
use crate::state::{self, StudioState};

const INITIAL_PREVIOUS_LIMIT: usize = 6;
const BLUE: &str = "#3B82F6";

#[derive(Default)]
pub(crate) struct LineageView {
    pub running: Vec<LineageEntry>,
    pub previous: Vec<LineageEntry>,
    previous_count: usize,
    collapsed: bool,
}

impl LineageView {
    pub(crate) fn has_any(&self) -> bool {
        !self.running.is_empty() || self.previous_count > 0
    }
}

pub(crate) struct LineageEntry {
    pub session: SessionMeta,
    pub task: Option<TaskView>,
    duration_ms: Option<u64>,
    indent: u16,
    pub selected: bool,
}

struct LineageCtx<'a> {
    root_id: &'a str,
    selected: &'a str,
    now_ms: u64,
    running_ids: &'a BTreeMap<String, u64>,
    active: &'a BTreeSet<String>,
    parents: &'a BTreeMap<String, String>,
}

pub(crate) async fn load<H: Host>(
    host: &H,
    studio: &StudioState,
    sessions: &[SessionMeta],
    active: &BTreeSet<String>,
    legacy_tasks: &[DelegatedTask],
) -> LineageView {
    let Some(selected) = studio.selected_session_id.as_deref() else {
        return LineageView::default();
    };
    let root_id = root_of(selected, sessions).to_owned();
    let running_ids = load_running(host, &children_of(&root_id, sessions)).await;
    let tasks = load_task_views(host, &root_id, legacy_tasks).await;
    let parents = build_parent_map(sessions, &tasks);
    let ctx = LineageCtx {
        root_id: &root_id,
        selected,
        now_ms: clock::now_ms(),
        running_ids: &running_ids,
        active,
        parents: &parents,
    };
    let entries = build_entries(sessions, &tasks, &root_id, &ctx);
    let mut view = LineageView {
        collapsed: state::load_lineage_collapsed(host).await,
        ..LineageView::default()
    };
    for (entry, running) in entries {
        if running {
            view.running.push(entry);
        } else {
            view.previous.push(entry);
        }
    }
    view.previous_count = view.previous.len();
    trim_previous_entries(host, &mut view.previous).await;
    view
}

async fn load_task_views<H: Host>(
    host: &H,
    root_id: &str,
    legacy_tasks: &[DelegatedTask],
) -> Vec<TaskView> {
    let request = ListTaskViewsReq {
        root_session_id: Some(root_id.to_owned()),
        parent_session_id: None,
    };
    let mut tasks =
        call_json::<_, _, ListTaskViewsRes>(host, services::ORCHESTRATION, "list_task_views", &request)
            .await
            .map_or_else(|_| Vec::new(), |response| response.tasks);
    for task in legacy_tasks {
        if !tasks.iter().any(|view| view.task_id == task.task_id) {
            tasks.push(view_from_delegated(task));
        }
    }
    tasks.sort_by(|left, right| creation_key(left).cmp(&creation_key(right)));
    tasks
}

fn creation_key(task: &TaskView) -> (bool, u64, u64, &str) {
    (
        task.created_seq == 0,
        task.created_seq,
        task.started_at_ms.unwrap_or(u64::MAX),
        task.task_id.as_str(),
    )
}

fn view_from_delegated(task: &DelegatedTask) -> TaskView {
    TaskView {
        task_id: task.task_id.clone(),
        parent_session_id: task.parent_session_id.clone(),
        child_session_id: task.child_session_id.clone(),
        title: task.title.clone(),
        work_state: task.work_state,
        provider_id: task.provider_id.clone(),
        model: task.model.clone(),
        reasoning_effort: task.reasoning_effort,
        summary: task.summary.clone(),
        error: task.error.clone(),
        started_at_ms: task.started_at_ms,
        finished_at_ms: task.finished_at_ms,
        created_seq: task.created_seq,
        revision: task.updated_seq,
    }
}

fn build_parent_map(sessions: &[SessionMeta], tasks: &[TaskView]) -> BTreeMap<String, String> {
    let mut parents = BTreeMap::new();
    for session in sessions {
        if let Some(parent) = &session.parent_session_id {
            parents.insert(session.id.clone(), parent.clone());
        }
    }
    for task in tasks {
        parents
            .entry(task.child_session_id.clone())
            .or_insert_with(|| task.parent_session_id.clone());
    }
    parents
}

fn build_entries(
    sessions: &[SessionMeta],
    tasks: &[TaskView],
    root_id: &str,
    ctx: &LineageCtx<'_>,
) -> Vec<(LineageEntry, bool)> {
    let by_child = latest_task_by_child(tasks);
    let mut entries = Vec::new();
    let mut seen = BTreeSet::new();
    for session in children_of(root_id, sessions) {
        let task = by_child.get(session.id.as_str()).map(|view| (*view).clone());
        let running = is_running(&session.id, task.as_ref(), ctx);
        seen.insert(session.id.clone());
        entries.push((entry_for(session, task, ctx), running));
    }
    for task in tasks {
        if seen.contains(&task.child_session_id) {
            continue;
        }
        let session = synthetic_session(task);
        let running = is_running(&session.id, Some(task), ctx);
        entries.push((entry_for(session, Some(task.clone()), ctx), running));
    }
    entries
}

fn latest_task_by_child(tasks: &[TaskView]) -> BTreeMap<&str, &TaskView> {
    let mut by_child: BTreeMap<&str, &TaskView> = BTreeMap::new();
    for task in tasks {
        match by_child.get(task.child_session_id.as_str()) {
            Some(existing) if existing.revision >= task.revision => {}
            _ => {
                by_child.insert(task.child_session_id.as_str(), task);
            }
        }
    }
    by_child
}

fn synthetic_session(task: &TaskView) -> SessionMeta {
    SessionMeta {
        id: task.child_session_id.clone(),
        title: task.title.clone(),
        title_source: Default::default(),
        parent_session_id: Some(task.parent_session_id.clone()),
        forked_from_seq: None,
        kind: SessionKind::Subagent,
        archived: false,
        created_at_ms: task.started_at_ms.unwrap_or(0),
        updated_at_ms: task.finished_at_ms.unwrap_or(0),
    }
}

fn entry_for(session: SessionMeta, task: Option<TaskView>, ctx: &LineageCtx<'_>) -> LineageEntry {
    let title = task
        .as_ref()
        .map(|view| view.title.trim())
        .filter(|title| !title.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| session.title.clone());
    let mut session = session;
    session.title = title;
    let running = is_running(&session.id, task.as_ref(), ctx);
    let duration_ms = duration_for(&session, task.as_ref(), running, ctx.now_ms);
    let depth = depth_of(&session.id, ctx.root_id, ctx.parents);
    LineageEntry {
        selected: session.id == ctx.selected,
        session,
        task,
        duration_ms,
        indent: depth.saturating_sub(1),
    }
}

fn is_running(session_id: &str, task: Option<&TaskView>, ctx: &LineageCtx<'_>) -> bool {
    task.is_some_and(|view| is_task_active(view.work_state))
        || ctx.running_ids.contains_key(session_id)
        || ctx.active.contains(session_id)
}

fn is_task_active(state: WorkState) -> bool {
    matches!(
        state,
        WorkState::Working | WorkState::WaitingForChildren
    )
}

fn duration_for(
    session: &SessionMeta,
    task: Option<&TaskView>,
    running: bool,
    now_ms: u64,
) -> Option<u64> {
    if let Some(task) = task {
        let start = task.started_at_ms?;
        return if running || is_task_active(task.work_state) {
            Some(now_ms.saturating_sub(start))
        } else {
            task.finished_at_ms
                .map(|finished| finished.saturating_sub(start))
        };
    }
    if session.created_at_ms == 0 {
        return None;
    }
    if running {
        Some(now_ms.saturating_sub(session.created_at_ms))
    } else {
        (session.updated_at_ms > session.created_at_ms)
            .then(|| session.updated_at_ms.saturating_sub(session.created_at_ms))
    }
}

fn depth_of(id: &str, root_id: &str, parents: &BTreeMap<String, String>) -> u16 {
    let mut current = id;
    for depth in 1..=10_u16 {
        let Some(parent) = parents.get(current) else {
            return depth.saturating_sub(1);
        };
        if parent == root_id {
            return depth;
        }
        current = parent;
    }
    10
}

async fn trim_previous_entries(
    host: &impl Host,
    previous: &mut Vec<LineageEntry>,
) {
    if previous.is_empty() {
        return;
    }
    let selected = previous.iter().position(|entry| entry.selected);
    if selected.is_none() && !state::load_prev_agents_expanded(host).await {
        previous.clear();
    } else if !state::load_prev_agents_all(host).await {
        let start = previous.len().saturating_sub(INITIAL_PREVIOUS_LIMIT);
        if let Some(index) = selected.filter(|&index| index < start) {
            previous.drain(index + 1..start);
            previous.drain(..index);
        } else {
            previous.drain(..start);
        }
    }
}

async fn load_running<H: Host>(host: &H, sessions: &[SessionMeta]) -> BTreeMap<String, u64> {
    let list_req = KvListReq {
        namespace: "loop_status".to_owned(),
        prefix: String::new(),
    };
    if let Ok(res) =
        call_json::<_, _, KvListRes>(host, services::STORAGE, "kv_list", &list_req).await
    {
        return res
            .entries
            .into_iter()
            .filter(|entry| entry.value.get("running").and_then(Value::as_bool) == Some(true))
            .map(|entry| (entry.key, entry.value["step"].as_u64().unwrap_or_default()))
            .collect();
    }
    let mut running = BTreeMap::new();
    for session in sessions.iter().take(24) {
        if turn_running(host, &session.id).await {
            running.insert(session.id.clone(), 0);
        }
    }
    running
}

pub(crate) async fn turn_running<H: Host>(host: &H, session_id: &str) -> bool {
    turn_status(host, session_id).await.running
}

pub(crate) async fn turn_status<H: Host>(host: &H, session_id: &str) -> TurnStatusRes {
    let request = TurnStatusReq {
        session_id: session_id.to_owned(),
    };
    match call_json::<_, _, TurnStatusRes>(host, services::RUNTIMES, "turn_status", &request).await
    {
        Ok(response) => response,
        Err(error) if service_unavailable(&error) => {
            call_json::<_, _, TurnStatusRes>(host, services::LOOP, "turn_status", &request)
                .await
                .unwrap_or_default()
        }
        Err(_) => TurnStatusRes::default(),
    }
}

pub(crate) fn root_of<'a>(selected_id: &'a str, sessions: &'a [SessionMeta]) -> &'a str {
    let mut current = selected_id;
    for _ in 0..8 {
        let Some(meta) = sessions.iter().find(|s| s.id == current) else {
            break;
        };
        if !meta.is_subagent() {
            return &meta.id;
        }
        let Some(parent) = meta.parent_session_id.as_deref() else {
            break;
        };
        current = parent;
    }
    current
}

fn children_of(root_id: &str, sessions: &[SessionMeta]) -> Vec<SessionMeta> {
    let mut seen = BTreeSet::new();
    let mut queue = VecDeque::new();
    let mut out = Vec::new();
    queue.push_back(root_id.to_owned());
    while let Some(parent_id) = queue.pop_front() {
        let mut children: Vec<_> = sessions
            .iter()
            .filter(|session| session.parent_session_id.as_deref() == Some(parent_id.as_str()))
            .collect();
        children.sort_by_key(|session| (session.created_at_ms, session.id.as_str()));
        for session in children {
            if seen.insert(session.id.clone()) {
                queue.push_back(session.id.clone());
                out.push(session.clone());
            }
        }
    }
    out
}

pub(crate) fn section(
    view: &LineageView,
    icons: &AgentIcons,
    inspect: Option<&StudioState>,
) -> UiNode {
    let mut items = vec![section_header(view, inspect)];
    if view.collapsed {
        return nodes::disclosure("toggle_lineage", false, 1, items);
    }
    for entry in &view.running {
        items.push(agent_row(entry, icons, true));
    }
    if view.previous_count > 0 {
        let open = !view.previous.is_empty();
        let mut previous = vec![previous_toggle_row(view.previous_count, open)];
        for entry in &view.previous {
            previous.push(agent_row(entry, icons, false));
        }
        if open && view.previous_count > view.previous.len() {
            previous.push(show_more_row(view.previous_count - view.previous.len()));
        }
        items.push(nodes::disclosure(
            "toggle_previous_agents",
            open,
            1,
            previous,
        ));
    }
    nodes::disclosure("toggle_lineage", true, 1, items)
}

fn section_header(view: &LineageView, inspect: Option<&StudioState>) -> UiNode {
    let title = if view.running.is_empty() {
        "Lineage".to_owned()
    } else {
        format!("Lineage · {} running", view.running.len())
    };
    let mut right = Vec::new();
    if let Some(studio) = inspect.filter(|studio| studio.selected_session_id.is_some()) {
        right.push(
            Action::new("lineage-open-agents", SERVICE, "set_drawer")
                .icon("arrow-up-right")
                .tooltip("Inspect agents and swarm")
                .variant(ButtonVariant::CompactIcon)
                .payload(studio.payload(json!({"drawer":"agents"})))
                .build(),
        );
    }
    right.push(
        Action::new("lineage-collapse-toggle", SERVICE, "toggle_lineage")
            .icon(if view.collapsed {
                "chevron-down"
            } else {
                "chevron-up"
            })
            .tooltip(if view.collapsed {
                "Expand lineage"
            } else {
                "Collapse lineage"
            })
            .variant(ButtonVariant::CompactIcon)
            .build(),
    );
    nodes::boxed(
        NodeStyle {
            padding_y: Some(1),
            ..nodes::row_style()
        },
        vec![
            nodes::text(title, TextSize::Xs, UiTone::Muted),
            nodes::row(4, right),
        ],
    )
}

fn previous_toggle_row(count: usize, expanded: bool) -> UiNode {
    let chevron = if expanded {
        "chevron-down"
    } else {
        "chevron-right"
    };
    let right_items = vec![
        nodes::mono(count.to_string(), TextSize::Xs, UiTone::Muted),
        nodes::icon(chevron, 13, UiTone::Muted),
    ];
    UiNode::Clickable {
        id: "previous-agents-toggle".to_owned(),
        style: nodes::row_style(),
        active: false,
        service: SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "toggle_previous_agents".to_owned(),
        payload: json!({}),
        children: vec![
            nodes::text("Previous agents", TextSize::Sm, UiTone::Default),
            nodes::row(6, right_items),
        ],
        context_menu: Vec::new(),
    }
}

fn show_more_row(remaining: usize) -> UiNode {
    let label = format!("Show {remaining} more");
    UiNode::Clickable {
        id: "previous-agents-show-more".to_owned(),
        style: NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            padding_x: Some(6),
            padding_y: Some(5),
            radius: Some(7),
            gap: Some(8),
            ..NodeStyle::default()
        },
        active: false,
        service: SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "show_all_previous_agents".to_owned(),
        payload: json!({}),
        children: vec![
            nodes::icon("plus", 12, UiTone::Muted),
            nodes::text(label, TextSize::Xs, UiTone::Muted),
        ],
        context_menu: Vec::new(),
    }
}

fn row_icon_name<'a>(entry: &LineageEntry, icons: &'a AgentIcons) -> &'a str {
    if entry.session.is_subagent() || entry.session.title.starts_with('@') {
        icons.for_session(&entry.session.id)
    } else {
        "git-branch"
    }
}

fn active_dot() -> UiNode {
    nodes::boxed(
        NodeStyle {
            width: Some(7),
            height: Some(7),
            radius: Some(4),
            colors: Some(NodeColors {
                bg: Some(BLUE.to_owned()),
                ..NodeColors::default()
            }),
            ..NodeStyle::default()
        },
        Vec::new(),
    )
}

fn cancel_task_action(task: &TaskView) -> UiNode {
    Action::new(
        &format!("cancel-{}", task.task_id),
        services::ORCHESTRATION,
        "cancel_task",
    )
    .icon("x")
    .tooltip("Cancel subagent")
    .variant(ButtonVariant::CompactIcon)
    .payload(json!({ "task_id": &task.task_id }))
    .build()
}

fn agent_row_left(entry: &LineageEntry, icons: &AgentIcons, running: bool) -> UiNode {
    let tone = if entry.selected {
        UiTone::Accent
    } else if running {
        UiTone::Default
    } else {
        UiTone::Muted
    };
    let mut left = vec![nodes::icon(row_icon_name(entry, icons), 16, tone)];
    if running {
        left.push(active_dot());
    }
    let title_tone = if entry.selected {
        UiTone::Accent
    } else {
        UiTone::Default
    };
    let title = truncate_title(&entry.session.title, 32);
    let label = if running {
        nodes::bold(title, TextSize::Sm, title_tone)
    } else {
        nodes::text(title, TextSize::Sm, title_tone)
    };
    left.push(nodes::single_line(label));
    nodes::boxed(
        NodeStyle {
            flex_grow: Some(1),
            ..nodes::inline_style(7)
        },
        left,
    )
}

fn agent_row_right(entry: &LineageEntry, running: bool) -> UiNode {
    let mut right = Vec::new();
    if let Some(duration) = entry.duration_ms {
        right.push(nodes::mono(
            format_duration_compact(duration),
            TextSize::Xs,
            UiTone::Muted,
        ));
    }
    if running
        && let Some(task) = entry.task.as_ref()
        && is_task_active(task.work_state)
        && !task.task_id.is_empty()
    {
        right.push(cancel_task_action(task));
    }
    nodes::boxed(nodes::inline_style(6), right)
}

fn agent_row(entry: &LineageEntry, icons: &AgentIcons, running: bool) -> UiNode {
    let left = agent_row_left(entry, icons, running);
    let right = agent_row_right(entry, running);
    let mut style = nodes::row_style();
    style.padding_x = Some(8 + entry.indent.saturating_mul(10));
    style.bg = entry.selected.then_some(SurfaceBg::AccentSoft);
    UiNode::Clickable {
        id: format!("lineage-{}", entry.session.id),
        style,
        active: entry.selected,
        service: "service.ui.shell".to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "select_session".to_owned(),
        payload: json!({ "session_id": &entry.session.id }),
        children: vec![left, right],
        context_menu: vec![copy_id_item(&entry.session.id)],
    }
}

fn format_duration_compact(ms: u64) -> String {
    let total = ms / 1000;
    if total < 60 {
        format!("{total}s")
    } else if total < 3600 {
        format!("{}m", total / 60)
    } else {
        format!("{}h", total / 3600)
    }
}

fn copy_id_item(session_id: &str) -> DropdownItem {
    DropdownItem {
        id: format!("ctx-lineage-copy-{session_id}"),
        label: "Copy thread ID".to_owned(),
        subtitle: Some(session_id.to_owned()),
        icon: Some("copy".to_owned()),
        badge: None,
        group: None,
        group_icon: None,
        subgroup: None,
        subgroup_icon: None,
        detail: None,
        divider: MenuDivider::None,
        active: false,
        disabled: false,
        tone: UiTone::Default,
        service: "client.clipboard".to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "copy".to_owned(),
        payload: json!({ "text": session_id }),
        pin: None,
    }
}

fn truncate_title(text: &str, max_chars: usize) -> String {
    let single: String = text.split_whitespace().collect::<Vec<&str>>().join(" ");
    let count = single.chars().count();
    if count <= max_chars {
        return single;
    }
    let prefix: String = single.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{prefix}…")
}

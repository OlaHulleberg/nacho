mod icons;

use std::collections::BTreeSet;

pub(crate) use icons::{AgentIcons, target_label};
use nacho_contracts::orchestration::{
    DelegatedTask, ListTasksReq, ListTasksRes, TaskRole, WorkState,
};
use nacho_contracts::protocol::ParallelCall;
use nacho_contracts::services;
use nacho_contracts::session::{ListSessionsRes, SessionMeta};
use nacho_contracts::swarm::{
    ListSwarmsRes, SwarmBoard, SwarmMember, SwarmMemberState, SwarmMessage, SwarmReadReq,
    SwarmReadRes,
};
use nacho_contracts::ui::{
    Align, Axis, ButtonVariant, DropdownItem, Justify, MenuDivider, NodeStyle, SurfaceBg, TextSize,
    UiNode, UiTone,
};
use serde_json::{Value, json};

use crate::host::{Host, call_json, decode};
use crate::lineage::{self, LineageView};
use crate::manifest::ID;
use crate::nodes::{self, Action};
use crate::state::StudioState;

const TASK_LIMIT: usize = 12;

pub(crate) struct AgentsView {
    tasks: Vec<DelegatedTask>,
    board: Option<SwarmBoard>,
    messages: Vec<SwarmMessage>,
    pub active_count: usize,
    pub lineage: LineageView,
    pub icons: AgentIcons,
}


pub(crate) fn sessions_call() -> ParallelCall {
    ParallelCall {
        service: services::SESSION.to_owned(),
        method: "list_sessions".to_owned(),
        input: Value::Null,
    }
}

pub(crate) fn tasks_call() -> ParallelCall {
    ParallelCall {
        service: services::ORCHESTRATION.to_owned(),
        method: "list_tasks".to_owned(),
        input: json!(ListTasksReq {
            parent_session_id: None,
        }),
    }
}

pub(crate) async fn load_from_batch<H: Host>(
    host: &H,
    studio: &StudioState,
    raw_sessions: Option<Value>,
    raw_tasks: Option<Value>,
) -> AgentsView {
    let sessions: Vec<SessionMeta> = raw_sessions
        .and_then(|v| decode::<ListSessionsRes>(v).ok())
        .map_or_else(Vec::new, |r| r.sessions);
    let selected = studio.selected_session_id.as_deref();
    let scope = selected.map(|id| lineage::root_of(id, &sessions));
    let tasks = filter_tasks(raw_tasks, scope);
    let (board, messages) = load_swarm(host, selected, scope).await;
    let mut active = active_sessions(&tasks, board.as_ref());
    let lineage = lineage::load(host, studio, &sessions, &active, &tasks).await;
    active.extend(lineage.running.iter().map(|e| e.session.id.clone()));
    let mut view = AgentsView {
        tasks,
        board,
        messages,
        active_count: active.len(),
        lineage,
        icons: AgentIcons::default(),
    };
    view.icons = icons::load(host, &view, studio.drawer_is("agents")).await;
    view
}

fn filter_tasks(raw_tasks: Option<Value>, session_id: Option<&str>) -> Vec<DelegatedTask> {
    let Some(res) = raw_tasks.and_then(|v| decode::<ListTasksRes>(v).ok()) else {
        return Vec::new();
    };
    let Some(selected) = session_id else {
        return res.tasks;
    };
    res.tasks
        .into_iter()
        .filter(|task| task.parent_session_id == selected || task.child_session_id == selected)
        .collect()
}

fn active_sessions(tasks: &[DelegatedTask], board: Option<&SwarmBoard>) -> BTreeSet<String> {
    let tasks = tasks
        .iter()
        .filter(|task| {
            matches!(
                task.work_state,
                WorkState::Working | WorkState::WaitingForChildren
            )
        })
        .map(|task| task.child_session_id.clone());
    let workers = board
        .into_iter()
        .flat_map(|board| &board.members)
        .filter(|m| !m.is_coordinator && m.state == SwarmMemberState::Working)
        .map(|m| m.session_id.clone());
    tasks.chain(workers).collect()
}

async fn load_swarm<H: Host>(
    host: &H,
    session_id: Option<&str>,
    root_session_id: Option<&str>,
) -> (Option<SwarmBoard>, Vec<SwarmMessage>) {
    for sid in [session_id, root_session_id].into_iter().flatten() {
        let req = SwarmReadReq {
            session_id: Some(sid.to_owned()),
            board_id: None,
            after_seq: 0,
            limit: Some(40),
            full: true,
            ..Default::default()
        };
        if let Ok(res) = call_json::<_, _, SwarmReadRes>(host, services::SWARM, "read", &req).await
            && res.board.is_some()
        {
            return (res.board, res.messages);
        }
    }
    if session_id.is_some() {
        return (None, Vec::new());
    }
    let Ok(list) =
        call_json::<_, _, ListSwarmsRes>(host, services::SWARM, "list_boards", &Value::Null).await
    else {
        return (None, Vec::new());
    };
    let Some(first) = list.boards.into_iter().next() else {
        return (None, Vec::new());
    };
    let read_req = SwarmReadReq {
        session_id: None,
        board_id: Some(first.board_id.clone()),
        after_seq: 0,
        limit: Some(40),
        full: true,
        ..Default::default()
    };
    match call_json::<_, _, SwarmReadRes>(host, services::SWARM, "read", &read_req).await {
        Ok(res) => (res.board.or(Some(first)), res.messages),
        Err(_) => (Some(first), Vec::new()),
    }
}

pub(crate) fn panel(view: &AgentsView, studio: &StudioState) -> Vec<UiNode> {
    let mut children = Vec::new();
    if view.lineage.has_any() {
        children.push(lineage::section(&view.lineage, &view.icons, None));
    } else if !view.tasks.is_empty() {
        children.push(section_header("bot", "Subagents", view.tasks.len()));
        let start = view.tasks.len().saturating_sub(TASK_LIMIT);
        for task in &view.tasks[start..] {
            let icon = view.icons.for_session(&task.child_session_id);
            children.push(task_card(task, studio.selected_session_id.as_deref(), icon));
        }
    }
    if let Some(board) = &view.board {
        if !children.is_empty() {
            children.push(UiNode::Divider);
        }
        children.extend(swarm_section(board, view, studio.selected_session_id.as_deref()));
    }
    if children.is_empty() {
        children.push(empty_agents());
    }
    children
}

fn empty_agents() -> UiNode {
    nodes::boxed(
        NodeStyle {
            padding_x: Some(8),
            padding_y: Some(12),
            gap: Some(8),
            ..NodeStyle::default()
        },
        vec![
            nodes::row(
                8,
                vec![
                    nodes::icon("bot", 16, UiTone::Accent),
                    nodes::bold("No agents in this thread yet", TextSize::Sm, UiTone::Default),
                ],
            ),
            nodes::text(
                "Ask in chat to delegate a task. Track subagents and background work here.",
                TextSize::Sm,
                UiTone::Muted,
            ),
            Action::new("workbench-draft-task", "client.input", "insert")
                .label("Add example to draft")
                .payload(json!({
                    "field_id": "prompt",
                    "text": "Ask a subagent to review my changes and summarize its findings."
                }))
                .build(),
        ],
    )
}

fn section_header(icon: &str, label: &str, count: usize) -> UiNode {
    nodes::boxed(
        nodes::row_style(),
        vec![
            nodes::row(
                7,
                vec![
                    nodes::icon(icon, 15, UiTone::Accent),
                    nodes::bold(label, TextSize::Sm, UiTone::Default),
                ],
            ),
            nodes::mono(count.to_string(), TextSize::Xs, UiTone::Muted),
        ],
    )
}

fn task_card(task: &DelegatedTask, selected_session: Option<&str>, icon: &str) -> UiNode {
    let active = selected_session == Some(task.child_session_id.as_str());
    let header = task_card_header(task, icon);
    let mut meta_items = vec![
        nodes::badge(role_name(task.role), UiTone::Muted),
        nodes::mono(&task.task_id, TextSize::Xs, UiTone::Muted),
    ];
    if let Some(target) = task_target_label(task) {
        meta_items.push(nodes::text(truncate(&target, 34), TextSize::Xs, UiTone::Muted));
    }
    let meta = nodes::row(6, meta_items);
    let mut card_children = vec![header, meta];
    if let Some(branch) = task.worktree_branch.as_deref().filter(|b| !b.is_empty()) {
        card_children.push(nodes::row(
            4,
            vec![
                nodes::icon("git-branch", 12, UiTone::Muted),
                nodes::mono(truncate(branch, 32), TextSize::Xs, UiTone::Muted),
            ],
        ));
    }
    if let Some(summary) = task.summary.as_deref().or(task.error.as_deref()) {
        card_children.push(nodes::text(
            truncate(summary, 96),
            TextSize::Xs,
            UiTone::Muted,
        ));
    }
    UiNode::Clickable {
        id: format!("agent-task-{}", task.task_id),
        style: NodeStyle {
            axis: Axis::Vertical,
            padding_x: Some(10),
            padding_y: Some(8),
            gap: Some(4),
            radius: Some(8),
            bg: active.then_some(SurfaceBg::AccentSoft),
            ..NodeStyle::default()
        },
        active,
        service: "service.ui.shell".to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "select_session".to_owned(),
        payload: json!({ "session_id": &task.child_session_id }),
        children: card_children,
        context_menu: vec![copy_thread_id_item(&task.child_session_id)],
    }
}

fn task_target_label(task: &DelegatedTask) -> Option<String> {
    let model = task
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let effort = task.reasoning_effort.map(|e| e.as_str());
    match (model, effort) {
        (Some(m), Some(e)) => Some(format!("{m} · {e}")),
        (Some(m), None) => Some(m.to_owned()),
        (None, Some(e)) => Some(e.to_owned()),
        (None, None) => None,
    }
}

fn task_card_header(task: &DelegatedTask, icon: &str) -> UiNode {
    let (state_label, state_tone) = work_state_badge(task.work_state);
    let mut right = vec![nodes::badge(state_label, state_tone)];
    if matches!(
        task.work_state,
        WorkState::Working | WorkState::WaitingForChildren
    ) {
        right.push(
            Action::new(
                &format!("cancel-{}", task.task_id),
                services::ORCHESTRATION,
                "cancel_task",
            )
            .icon("x")
            .tooltip("Cancel subagent")
            .variant(ButtonVariant::CompactIcon)
            .payload(json!({ "task_id": &task.task_id }))
            .build(),
        );
    }
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            justify: Some(Justify::Between),
            gap: Some(6),
            ..NodeStyle::default()
        },
        vec![
            nodes::row(
                6,
                vec![
                    nodes::icon(icon, 16, state_tone),
                    nodes::bold(truncate(&task.title, 22), TextSize::Xs, UiTone::Default),
                ],
            ),
            nodes::row(4, right),
        ],
    )
}

fn swarm_section(board: &SwarmBoard, view: &AgentsView, selected: Option<&str>) -> Vec<UiNode> {
    let mut children = vec![
        section_header("users", "Swarm Board", board.members.len()),
        nodes::bold(&board.title, TextSize::Sm, UiTone::Default),
    ];
    for member in &board.members {
        children.push(member_row(
            board,
            member,
            selected == Some(&member.session_id),
            view.icons.for_session(&member.session_id),
        ));
    }
    children.push(UiNode::Divider);
    children.push(section_header(
        "message-square",
        "Messages",
        view.messages.len(),
    ));
    if view.messages.is_empty() {
        children.push(nodes::text(
            "No board messages yet.",
            TextSize::Xs,
            UiTone::Muted,
        ));
    } else {
        let start = view.messages.len().saturating_sub(14);
        for msg in &view.messages[start..] {
            children.push(message_row(msg));
        }
    }
    children.push(swarm_composer(board));
    children
}

fn member_row(board: &SwarmBoard, member: &SwarmMember, active: bool, icon: &str) -> UiNode {
    let (label, tone) = member_state_badge(member.state);
    let mut right = vec![nodes::badge(label, tone)];
    if !member.is_coordinator && member.state != SwarmMemberState::Killed {
        right.push(
            Action::new(
                &format!("swarm-kill-{}", member.name),
                services::SWARM,
                "kill_member",
            )
            .icon("x")
            .tooltip("Stop worker")
            .variant(ButtonVariant::CompactIcon)
            .payload(json!({
                "session_id": &board.coordinator_session_id,
                "name": &member.name
            }))
            .build(),
        );
    }
    let mut left = vec![
        nodes::icon(icon, 16, tone),
        nodes::mono(format!("@{}", member.name), TextSize::Xs, UiTone::Default),
    ];
    if let Some(seq) = member.last_post_seq {
        left.push(nodes::mono(format!("#{seq}"), TextSize::Xs, UiTone::Muted));
    }
    UiNode::Clickable {
        id: format!("swarm-member-{}", member.name),
        style: NodeStyle {
            bg: active.then_some(SurfaceBg::AccentSoft),
            ..nodes::row_style()
        },
        active,
        service: "service.ui.shell".to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "select_session".to_owned(),
        payload: json!({ "session_id": &member.session_id }),
        children: vec![nodes::row(6, left), nodes::row(4, right)],
        context_menu: vec![copy_thread_id_item(&member.session_id)],
    }
}

fn copy_thread_id_item(session_id: &str) -> DropdownItem {
    DropdownItem {
        id: format!("ctx-agent-copy-{session_id}"),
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

fn message_row(msg: &SwarmMessage) -> UiNode {
    let header = nodes::row(
        6,
        vec![
            nodes::mono(format!("#{}", msg.seq), TextSize::Xs, UiTone::Muted),
            nodes::bold(format!("@{}", msg.author), TextSize::Xs, UiTone::Accent),
        ],
    );
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            padding_x: Some(8),
            padding_y: Some(6),
            gap: Some(3),
            radius: Some(7),
            bg: Some(SurfaceBg::Code),
            ..NodeStyle::default()
        },
        vec![
            header,
            nodes::text(truncate(&msg.body, 220), TextSize::Xs, UiTone::Default),
        ],
    )
}

fn swarm_composer(board: &SwarmBoard) -> UiNode {
    let input = UiNode::TextInput {
        field_id: "swarm_post_input".to_owned(),
        placeholder: "Post to board (@worker or @all)...".to_owned(),
        value: String::new(),
        icon: Some("send".to_owned()),
        shortcut_hint: None,
        masked: false,
        service: services::SWARM.to_owned(),
        plugin_id: ID.to_owned(),
        submit_action: Some("post_message".to_owned()),
    };
    let send = Action::new("swarm-post-send", services::SWARM, "post_message")
        .icon("send")
        .label("Post")
        .variant(ButtonVariant::Secondary)
        .payload(json!({ "board_id": &board.board_id }))
        .build();
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(6),
            padding_y: Some(4),
            ..NodeStyle::default()
        },
        vec![input, send],
    )
}

fn work_state_badge(state: WorkState) -> (&'static str, UiTone) {
    match state {
        WorkState::Working => ("Working", UiTone::Accent),
        WorkState::WaitingForChildren => ("Waiting", UiTone::Warning),
        WorkState::ResultAvailable => ("Done", UiTone::Success),
        WorkState::Cancelled => ("Cancelled", UiTone::Muted),
        WorkState::Failed => ("Failed", UiTone::Danger),
    }
}

fn member_state_badge(state: SwarmMemberState) -> (&'static str, UiTone) {
    match state {
        SwarmMemberState::Working => ("Working", UiTone::Accent),
        SwarmMemberState::Waiting => ("Waiting", UiTone::Success),
        SwarmMemberState::Stopped => ("Stopped", UiTone::Muted),
        SwarmMemberState::Killed => ("Killed", UiTone::Danger),
    }
}

fn role_name(role: TaskRole) -> &'static str {
    match role {
        TaskRole::Implementation => "impl",
        role => role_label(role),
    }
}

pub(crate) fn role_label(role: TaskRole) -> &'static str {
    match role {
        TaskRole::Implementation => "implementation",
        TaskRole::Research => "research",
        TaskRole::Review => "review",
        TaskRole::Design => "design",
        TaskRole::Test => "test",
        TaskRole::General => "general",
    }
}

fn truncate(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_owned();
    }
    let prefix: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{prefix}…")
}

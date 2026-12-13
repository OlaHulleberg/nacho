use std::collections::{BTreeMap, BTreeSet, VecDeque};

use nacho_contracts::services;
use nacho_contracts::session::{ListSessionsRes, SessionMeta};
use nacho_contracts::storage::{KvListReq, KvListRes};
use nacho_contracts::tools::{TurnStatusReq, TurnStatusRes};
use nacho_contracts::ui::{
    Align, Axis, ButtonVariant, DropdownItem, MenuDivider, NodeStyle, SurfaceBg, TextSize, UiNode,
    UiTone,
};
use serde_json::{Value, json};

use crate::agents::AgentIcons;
use crate::host::{Host, call_json, service_unavailable};
use crate::manifest::{ID, SERVICE};
use crate::nodes::{self, Action};
use crate::state::{self, StudioState};

const INITIAL_PREVIOUS_LIMIT: usize = 6;

#[derive(Default)]
pub(crate) struct LineageView {
    pub running: Vec<LineageEntry>,
    pub previous: Vec<LineageEntry>,
    previous_count: usize,
}

impl LineageView {
    pub(crate) fn has_any(&self) -> bool {
        !self.running.is_empty() || self.previous_count > 0
    }
}

pub(crate) struct LineageEntry {
    pub session: SessionMeta,
    step: Option<u64>,
    pub selected: bool,
}

pub(crate) async fn load<H: Host>(
    host: &H,
    studio: &StudioState,
    sessions: &[SessionMeta],
    active: &BTreeSet<String>,
) -> LineageView {
    let Some(selected) = studio.selected_session_id.as_deref() else {
        return LineageView::default();
    };
    let children = descendants_of(root_of(selected, sessions), sessions);
    if children.is_empty() {
        return LineageView::default();
    }
    let running_ids = load_running(host, &children).await;
    let mut view = LineageView::default();
    for session in children {
        let step = running_ids
            .get(&session.id)
            .copied()
            .or_else(|| active.contains(&session.id).then_some(0));
        let entry = LineageEntry {
            step,
            selected: session.id == selected,
            session,
        };
        if step.is_some() {
            view.running.push(entry);
        } else {
            view.previous.push(entry);
        }
    }
    view.previous_count = view.previous.len();
    if !view.previous.is_empty() {
        let selected = view.previous.iter().position(|entry| entry.selected);
        if selected.is_none() && !state::load_prev_agents_expanded(host).await {
            view.previous.clear();
        } else if !state::load_prev_agents_all(host).await {
            view.previous
                .truncate(INITIAL_PREVIOUS_LIMIT.max(selected.map_or(0, |n| n + 1)));
        }
    }
    view
}

pub(crate) async fn load_sessions<H: Host>(host: &H) -> Vec<SessionMeta> {
    call_json::<_, _, ListSessionsRes>(host, services::SESSION, "list_sessions", &Value::Null)
        .await
        .map_or_else(|_| Vec::new(), |response| response.sessions)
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

fn descendants_of(root_id: &str, sessions: &[SessionMeta]) -> Vec<SessionMeta> {
    let mut seen = BTreeSet::new();
    let mut queue = VecDeque::new();
    let mut out = Vec::new();
    queue.push_back(root_id.to_owned());
    while let Some(parent_id) = queue.pop_front() {
        for session in sessions {
            if session.parent_session_id.as_deref() == Some(parent_id.as_str())
                && seen.insert(session.id.clone())
            {
                queue.push_back(session.id.clone());
                out.push(session.clone());
            }
        }
    }
    out
}

pub(crate) fn section(view: &LineageView, icons: &AgentIcons, inspect: Option<&str>) -> UiNode {
    let mut items = Vec::new();
    if !view.running.is_empty() {
        items.push(section_header(view, inspect));
        for entry in &view.running {
            items.push(agent_row(entry, icons));
        }
    }
    if view.previous_count > 0 {
        let open = !view.previous.is_empty();
        items.push(previous_toggle_row(view.previous_count, open));
        for entry in &view.previous {
            items.push(agent_row(entry, icons));
        }
        if open && view.previous_count > view.previous.len() {
            items.push(show_more_row(view.previous_count - view.previous.len()));
        }
    }
    nodes::boxed(
        NodeStyle {
            gap: Some(1),
            ..NodeStyle::default()
        },
        items,
    )
}

fn section_header(view: &LineageView, inspect: Option<&str>) -> UiNode {
    let title = format!("Subagents · {} running", view.running.len());
    let mut children = vec![nodes::text(title, TextSize::Xs, UiTone::Muted)];
    if let Some(session_id) = inspect {
        children.push(
            Action::new("lineage-open-agents", SERVICE, "set_drawer")
                .icon("arrow-up-right")
                .tooltip("Inspect agents and swarm")
                .variant(ButtonVariant::CompactIcon)
                .payload(json!({"drawer": "agents", "session_id": session_id}))
                .build(),
        );
    }
    nodes::boxed(
        NodeStyle {
            padding_y: Some(1),
            ..nodes::row_style()
        },
        children,
    )
}

fn previous_toggle_row(count: usize, expanded: bool) -> UiNode {
    let chevron = if expanded {
        "chevron-down"
    } else {
        "chevron-right"
    };
    let left = nodes::row(
        7,
        vec![
            nodes::icon("bot", 15, UiTone::Muted),
            nodes::text("Previous agents", TextSize::Sm, UiTone::Default),
        ],
    );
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
        children: vec![left, nodes::row(6, right_items)],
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

fn agent_row(entry: &LineageEntry, icons: &AgentIcons) -> UiNode {
    let tone = if entry.step.is_some() || entry.selected {
        UiTone::Accent
    } else {
        UiTone::Muted
    };
    let lead = nodes::icon(row_icon_name(entry, icons), 16, tone);
    let label = nodes::text(
        truncate_title(&entry.session.title, 32),
        TextSize::Sm,
        if entry.selected {
            UiTone::Accent
        } else {
            UiTone::Default
        },
    );
    let mut children = vec![nodes::row(7, vec![lead, label])];
    if let Some(step) = entry.step {
        let activity = if step > 0 {
            format!("Step {step}")
        } else {
            "Running".to_owned()
        };
        children.push(nodes::text(activity, TextSize::Xs, UiTone::Muted));
    } else if entry.selected {
        children.push(nodes::text("Viewing", TextSize::Xs, UiTone::Accent));
    }
    UiNode::Clickable {
        id: format!("lineage-{}", entry.session.id),
        style: NodeStyle {
            bg: entry.selected.then_some(SurfaceBg::AccentSoft),
            ..nodes::row_style()
        },
        active: entry.selected,
        service: "service.ui.shell".to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "select_session".to_owned(),
        payload: json!({ "session_id": &entry.session.id }),
        children,
        context_menu: vec![copy_id_item(&entry.session.id)],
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

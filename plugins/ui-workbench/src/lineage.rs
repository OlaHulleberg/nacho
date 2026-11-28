use std::collections::{BTreeSet, VecDeque};

use nacho_contracts::providers::ProviderStateRes;
use nacho_contracts::services;
use nacho_contracts::session::{ListSessionsRes, SessionMeta};
use nacho_contracts::tools::{TurnStatusReq, TurnStatusRes};
use nacho_contracts::ui::{
    Align, Axis, BorderSide, ButtonVariant, DropdownItem, Justify, MenuDivider, NodeStyle,
    TextSize, UiNode, UiTone,
};
use serde_json::{Value, json};

use crate::host::{Host, call_json};
use crate::manifest::ID;
use crate::nodes::{self, Action};
use crate::state::StudioState;

pub(crate) struct LineageView {
    pub root: Option<LineageEntry>,
    pub children: Vec<LineageEntry>,
    pub running_count: usize,
    pub provider_icon: Option<String>,
}

pub(crate) struct LineageEntry {
    pub session: SessionMeta,
    pub tag: &'static str,
    pub running: bool,
    pub selected: bool,
}

pub(crate) async fn load<H: Host>(host: &H, studio: &StudioState) -> LineageView {
    let sessions = load_sessions(host).await;
    let provider_icon = load_provider_icon(host).await;
    let running_ids = load_running(host, &sessions).await;
    partition(
        studio.selected_session_id.as_deref(),
        &sessions,
        &running_ids,
        provider_icon,
    )
}

async fn load_sessions<H: Host>(host: &H) -> Vec<SessionMeta> {
    call_json::<_, _, ListSessionsRes>(host, services::SESSION, "list_sessions", &Value::Null)
        .await
        .map_or_else(|_| Vec::new(), |response| response.sessions)
}

async fn load_provider_icon<H: Host>(host: &H) -> Option<String> {
    let state: ProviderStateRes =
        call_json(host, services::PROVIDERS, "get_state", &Value::Null)
            .await
            .ok()?;
    state
        .providers
        .iter()
        .find(|preset| preset.id == state.active_provider_id)
        .and_then(|preset| preset.icon.clone())
}

async fn load_running<H: Host>(host: &H, sessions: &[SessionMeta]) -> BTreeSet<String> {
    let mut running = BTreeSet::new();
    for session in sessions.iter().take(24) {
        let req = TurnStatusReq {
            session_id: session.id.clone(),
        };
        if call_json::<_, _, TurnStatusRes>(host, services::LOOP, "turn_status", &req)
            .await
            .is_ok_and(|res| res.running)
        {
            running.insert(session.id.clone());
        }
    }
    running
}

fn root_of<'a>(selected_id: &'a str, sessions: &'a [SessionMeta]) -> &'a str {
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

fn partition(
    selected_id: Option<&str>,
    sessions: &[SessionMeta],
    running_ids: &BTreeSet<String>,
    provider_icon: Option<String>,
) -> LineageView {
    let Some(selected) = selected_id else {
        return LineageView {
            root: None,
            children: Vec::new(),
            running_count: 0,
            provider_icon,
        };
    };
    let root_id = root_of(selected, sessions);
    let root_meta = sessions.iter().find(|s| s.id == root_id).cloned();
    let child_metas = descendants_of(root_id, sessions);
    let children: Vec<LineageEntry> = child_metas
        .into_iter()
        .map(|session| {
            let is_sel = session.id == selected;
            let running = running_ids.contains(&session.id);
            let tag = child_tag(running, is_sel, &session);
            LineageEntry {
                session,
                tag,
                running,
                selected: is_sel,
            }
        })
        .collect();
    let root = root_meta.filter(|_| !children.is_empty()).map(|session| {
        let running = running_ids.contains(&session.id);
        let is_sel = session.id == selected;
        let tag = if running {
            "Working"
        } else if is_sel {
            "Root"
        } else {
            "Parent"
        };
        LineageEntry {
            session,
            tag,
            running,
            selected: is_sel,
        }
    });
    let running_count = children.iter().filter(|e| e.running).count()
        + usize::from(root.as_ref().is_some_and(|e| e.running));
    LineageView {
        root,
        children,
        running_count,
        provider_icon,
    }
}

fn child_tag(running: bool, selected: bool, session: &SessionMeta) -> &'static str {
    if running {
        "Working"
    } else if selected {
        "Viewing"
    } else if session.title.starts_with('@') {
        "Swarm"
    } else if session.is_subagent() {
        "Subagent"
    } else {
        "Fork"
    }
}

pub(crate) fn section(view: &LineageView, has_selected: bool) -> UiNode {
    let mut items = vec![section_header(view, has_selected)];
    if let Some(root) = &view.root {
        items.push(tree_row(root, view.provider_icon.as_deref(), false));
        let child_rows: Vec<UiNode> = view
            .children
            .iter()
            .map(|entry| tree_row(entry, view.provider_icon.as_deref(), true))
            .collect();
        items.push(nodes::boxed(
            NodeStyle {
                axis: Axis::Vertical,
                padding_x: Some(10),
                gap: Some(4),
                border: Some(BorderSide::Left),
                ..NodeStyle::default()
            },
            child_rows,
        ));
    } else {
        items.push(nodes::text(
            "No subagents or forks on this thread.",
            TextSize::Xs,
            UiTone::Muted,
        ));
    }
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            padding_x: Some(12),
            padding_y: Some(10),
            gap: Some(6),
            ..NodeStyle::default()
        },
        items,
    )
}

fn section_header(view: &LineageView, has_selected: bool) -> UiNode {
    let title = if view.running_count > 0 {
        format!("Subagents · {} working", view.running_count)
    } else if !view.children.is_empty() {
        format!("Subagents · {}", view.children.len())
    } else {
        "Subagents".to_owned()
    };
    let mut header_items = vec![nodes::bold(title, TextSize::Xs, UiTone::Muted)];
    if has_selected {
        header_items.push(
            Action::new("workbench-fork", "service.ui.conversation", "fork_session")
                .icon("git-fork")
                .tooltip("Fork current thread")
                .variant(ButtonVariant::Icon)
                .build(),
        );
    }
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            justify: Some(Justify::Between),
            ..NodeStyle::default()
        },
        header_items,
    )
}

fn row_icon_name<'a>(
    entry: &LineageEntry,
    provider_icon: Option<&'a str>,
    is_child: bool,
) -> &'a str {
    if !is_child {
        provider_icon.unwrap_or("message-square")
    } else if entry.session.title.starts_with('@') {
        "sparkles"
    } else if entry.session.is_subagent() {
        "bot"
    } else {
        "git-branch"
    }
}

fn tree_row(entry: &LineageEntry, provider_icon: Option<&str>, is_child: bool) -> UiNode {
    let icon_name = row_icon_name(entry, provider_icon, is_child);
    let lead = if entry.running {
        UiNode::Spinner {
            label: None,
            size: Some(12),
        }
    } else {
        nodes::icon(
            icon_name,
            13,
            if entry.selected {
                UiTone::Accent
            } else {
                UiTone::Muted
            },
        )
    };
    let label = nodes::text(
        truncate_title(&entry.session.title, 22),
        TextSize::Xs,
        if entry.selected {
            UiTone::Default
        } else {
            UiTone::Muted
        },
    );
    let tone = if entry.running {
        UiTone::Accent
    } else if entry.selected {
        UiTone::Default
    } else {
        UiTone::Muted
    };
    UiNode::Clickable {
        id: format!("lineage-{}", entry.session.id),
        style: NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            justify: Some(Justify::Between),
            padding_x: Some(8),
            padding_y: Some(5),
            radius: Some(7),
            gap: Some(8),
            ..NodeStyle::default()
        },
        active: entry.selected,
        service: "service.ui.sidebar".to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "select_session".to_owned(),
        payload: json!({ "session_id": &entry.session.id }),
        children: vec![nodes::row(6, vec![lead, label]), nodes::badge(entry.tag, tone)],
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
        divider: MenuDivider::None,
        active: false,
        disabled: false,
        tone: UiTone::Default,
        service: "client.clipboard".to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "copy".to_owned(),
        payload: json!({ "text": session_id }),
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

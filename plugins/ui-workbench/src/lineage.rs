use std::collections::BTreeSet;

use nacho_contracts::providers::ProviderStateRes;
use nacho_contracts::services;
use nacho_contracts::session::{ListSessionsRes, SessionMeta};
use nacho_contracts::tools::{TurnStatusReq, TurnStatusRes};
use nacho_contracts::ui::{
    Align, Axis, ButtonVariant, DropdownItem, Justify, MenuDivider, NodeStyle, TextSize, UiNode,
    UiTone,
};
use serde_json::{Value, json};

use crate::host::{Host, call_json};
use crate::manifest::ID;
use crate::nodes::{self, Action};
use crate::state::StudioState;

pub(crate) struct LineageView {
    pub related: Vec<LineageEntry>,
    pub previous: Vec<LineageEntry>,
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
    partition(studio.selected_session_id.as_deref(), &sessions, &running_ids, provider_icon)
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
    for session in sessions.iter().take(12) {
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

fn partition(
    selected_id: Option<&str>,
    sessions: &[SessionMeta],
    running_ids: &BTreeSet<String>,
    provider_icon: Option<String>,
) -> LineageView {
    let selected_parent = selected_id.and_then(|id| {
        sessions
            .iter()
            .find(|session| session.id == id)
            .and_then(|session| session.parent_session_id.as_deref())
    });
    let mut related = Vec::new();
    let mut previous = Vec::new();
    for session in sessions {
        let selected = selected_id == Some(session.id.as_str());
        let running = running_ids.contains(&session.id);
        let is_child = selected_id.is_some()
            && session.parent_session_id.as_deref() == selected_id;
        let is_parent = selected_parent == Some(session.id.as_str());
        let is_sibling = selected_parent.is_some()
            && !selected
            && session.parent_session_id.as_deref() == selected_parent;
        if is_child || is_parent || is_sibling || running {
            let tag = entry_tag(running, selected, is_child, is_parent);
            related.push(LineageEntry {
                session: session.clone(),
                tag,
                running,
                selected,
            });
        } else if !selected {
            previous.push(LineageEntry {
                session: session.clone(),
                tag: "Thread",
                running: false,
                selected: false,
            });
        }
    }
    let running_count = related.iter().filter(|entry| entry.running).count();
    LineageView {
        related,
        previous,
        running_count,
        provider_icon,
    }
}

fn entry_tag(running: bool, selected: bool, is_child: bool, is_parent: bool) -> &'static str {
    if running {
        "Running"
    } else if selected {
        "Active"
    } else if is_child {
        "Fork"
    } else if is_parent {
        "Parent"
    } else {
        "Sibling"
    }
}

pub(crate) fn section(view: &LineageView, has_selected: bool) -> UiNode {
    let title = if view.running_count > 0 {
        format!("Lineage · {} running", view.running_count)
    } else if !view.related.is_empty() {
        format!("Lineage · {}", view.related.len())
    } else {
        "Lineage".to_owned()
    };
    let mut header_items = vec![nodes::text(title, TextSize::Xs, UiTone::Muted)];
    if has_selected {
        header_items.push(
            Action::new("workbench-fork", "service.ui.conversation", "fork_session")
                .icon("git-fork")
                .tooltip("Fork current thread")
                .variant(ButtonVariant::Icon)
                .build(),
        );
    }
    let header = nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            justify: Some(Justify::Between),
            ..NodeStyle::default()
        },
        header_items,
    );
    let mut children = vec![header];
    if view.related.is_empty() && view.previous.is_empty() {
        children.push(nodes::text(
            "Fork any message to branch a thread.",
            TextSize::Xs,
            UiTone::Muted,
        ));
    } else {
        for entry in &view.related {
            children.push(lineage_row(entry, view.provider_icon.as_deref()));
        }
        if !view.previous.is_empty() {
            children.push(previous_agents(&view.previous, view.provider_icon.as_deref()));
        }
    }
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            padding_x: Some(12),
            padding_y: Some(10),
            gap: Some(6),
            ..NodeStyle::default()
        },
        children,
    )
}

fn lineage_row(entry: &LineageEntry, provider_icon: Option<&str>) -> UiNode {
    let icon_name = provider_icon.unwrap_or(if entry.session.parent_session_id.is_some() {
        "git-branch"
    } else {
        "bot"
    });
    let mut left_items = vec![nodes::icon(
        icon_name,
        14,
        if entry.running {
            UiTone::Accent
        } else {
            UiTone::Default
        },
    )];
    if entry.running {
        left_items.push(UiNode::StatusDot {
            tone: UiTone::Accent,
            size: Some(6),
        });
    }
    left_items.push(nodes::text(
        truncate_title(&entry.session.title, 24),
        TextSize::Sm,
        UiTone::Default,
    ));
    let right = nodes::text(
        entry.tag,
        TextSize::Xs,
        if entry.running {
            UiTone::Accent
        } else {
            UiTone::Muted
        },
    );
    UiNode::Clickable {
        id: format!("lineage-{}", entry.session.id),
        style: NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            justify: Some(Justify::Between),
            padding_x: Some(8),
            padding_y: Some(6),
            radius: Some(8),
            gap: Some(8),
            ..NodeStyle::default()
        },
        active: entry.selected,
        service: "service.ui.sidebar".to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "select_session".to_owned(),
        payload: json!({ "session_id": &entry.session.id }),
        children: vec![nodes::row(7, left_items), right],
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

fn previous_agents(entries: &[LineageEntry], provider_icon: Option<&str>) -> UiNode {
    let rows = entries
        .iter()
        .take(12)
        .map(|entry| lineage_row(entry, provider_icon))
        .collect();
    UiNode::Collapsible {
        id: "workbench-previous-agents".to_owned(),
        title: "Previous threads".to_owned(),
        subtitle: None,
        trailing: Some(entries.len().to_string()),
        icon: Some("bot".to_owned()),
        tone: UiTone::Muted,
        default_open: false,
        children: rows,
    }
}

fn truncate_title(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_owned();
    }
    let prefix: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{prefix}…")
}

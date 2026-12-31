use nacho_contracts::ui::{DragSpec, DropSpec};

use super::*;

const PINNED_CHANNEL: &str = "nacho.ui.sidebar.pinned-threads";
const THREAD_CHANNEL: &str = "nacho.ui.sidebar.threads";

pub(super) fn active_threads<'a>(
    sessions: &'a [SessionMeta],
    projects: &ProjectView,
    query: &str,
    ui: &SidebarUiState,
) -> (Vec<&'a SessionMeta>, Vec<&'a SessionMeta>) {
    let order: HashMap<_, _> = ui
        .pinned_threads
        .iter()
        .enumerate()
        .map(|(i, id)| (id.as_str(), i))
        .collect();
    let (mut pinned, mut threads): (Vec<_>, Vec<_>) = sessions
        .iter()
        .filter(|session| {
            !session.is_subagent()
                && !session.archived
                && matches_thread(session, projects.project_name_for(&session.id), query)
        })
        .partition(|session| order.contains_key(session.id.as_str()));
    pinned.sort_unstable_by_key(|session| order[session.id.as_str()]);
    ui.sort_threads(&mut threads);
    (pinned, threads)
}

pub(super) fn cards(meta: &ThreadMeta<'_>, input: &ThreadListInput<'_>) -> Vec<UiNode> {
    let query = input.query();
    let (pinned, threads) =
        active_threads(input.sessions, input.projects, &query, input.sidebar_ui);
    if pinned.is_empty() && threads.is_empty() {
        return empty_threads(&query);
    }
    let pin_count = pinned.len();
    let mut children = Vec::with_capacity(pin_count + threads.len() + 2);
    if pin_count > 0 {
        children.push(heading("Pinned", pin_count > 1));
        children.extend(
            pinned
                .into_iter()
                .map(|session| thread_card(meta, session, true)),
        );
    }
    if !threads.is_empty() && (pin_count > 0 || threads.len() > 1) {
        children.push(heading("Threads", pin_count < 2 && threads.len() > 1));
    }
    children.extend(
        threads
            .into_iter()
            .map(|session| thread_card(meta, session, false)),
    );
    children
}

fn heading(label: &str, show_drag_hint: bool) -> UiNode {
    let mut children = vec![nodes::label(label, TextSize::Xs, UiTone::Muted, true)];
    if show_drag_hint {
        children.push(nodes::label(
            "Drag to reorder",
            TextSize::Xs,
            UiTone::Muted,
            false,
        ));
    }
    nodes::boxed(
        NodeStyle {
            key: Some(format!("sidebar-section-{label}")),
            axis: Axis::Horizontal,
            justify: Some(Justify::Between),
            padding_x: Some(10),
            padding_y: Some(4),
            ..Default::default()
        },
        children,
    )
}

pub(super) fn drag_style(session: &SessionMeta, pinned: bool) -> NodeStyle {
    if session.archived {
        return NodeStyle::default();
    }
    let (channel, action_id) = if pinned {
        (PINNED_CHANNEL, "reorder_pinned_thread")
    } else {
        (THREAD_CHANNEL, "reorder_thread")
    };
    let payload = json!({"session_id": session.id});
    NodeStyle {
        drag: Some(DragSpec {
            channel: channel.into(),
            payload: payload.clone(),
            preview_label: Some(truncate_label(&session.title, 36)),
        }),
        drop: Some(DropSpec {
            channel: channel.into(),
            service: SERVICE.into(),
            plugin_id: ID.into(),
            action_id: action_id.into(),
            payload,
        }),
        ..Default::default()
    }
}

pub(super) fn action(pinned: bool) -> (&'static str, &'static str) {
    if pinned {
        ("unpin_thread", "Unpin thread")
    } else {
        ("pin_thread", "Pin thread")
    }
}

pub(super) fn menu_item(session: &SessionMeta, pinned: bool) -> DropdownItem {
    let (action_id, label) = action(pinned);
    menu_action_item(ThreadMenuSpec {
        id: format!("ctx-pin-thread-{}", session.id),
        label,
        icon: "pin",
        tone: UiTone::Default,
        action_id,
        session_id: &session.id,
        divider: MenuDivider::None,
    })
}

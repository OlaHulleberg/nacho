use nacho_contracts::ui::{DragSpec, DropSpec};

use super::*;

const CHANNEL: &str = "nacho.ui.sidebar.pinned-threads";

pub(super) fn active_threads<'a>(
    sessions: &'a [SessionMeta],
    projects: &ProjectView,
    query: &str,
    pins: &[String],
) -> (Vec<&'a SessionMeta>, Vec<&'a SessionMeta>) {
    let order: HashMap<_, _> = pins
        .iter()
        .enumerate()
        .map(|(i, id)| (id.as_str(), i))
        .collect();
    let (mut pinned, recent): (Vec<_>, Vec<_>) = sessions
        .iter()
        .filter(|session| {
            !session.is_subagent()
                && !session.archived
                && matches_thread(session, projects.project_name_for(&session.id), query)
        })
        .partition(|session| order.contains_key(session.id.as_str()));
    pinned.sort_unstable_by_key(|session| order[session.id.as_str()]);
    (pinned, recent)
}

pub(super) fn cards(meta: &ThreadMeta<'_>, input: &ThreadListInput<'_>) -> Vec<UiNode> {
    let query = input.query();
    let (pinned, recent) = active_threads(
        input.sessions,
        input.projects,
        &query,
        &input.sidebar_ui.pinned_threads,
    );
    if pinned.is_empty() && recent.is_empty() {
        return empty_threads(&query);
    }
    let mut children = Vec::new();
    if !pinned.is_empty() {
        children.push(heading("Pinned", pinned.len() > 1));
        children.extend(
            pinned
                .into_iter()
                .map(|session| thread_card(meta, session, true)),
        );
        if !recent.is_empty() {
            children.push(heading("Recent", false));
        }
    }
    children.extend(
        recent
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
    if !pinned {
        return NodeStyle::default();
    }
    let payload = json!({"session_id": session.id});
    NodeStyle {
        drag: Some(DragSpec {
            channel: CHANNEL.into(),
            payload: payload.clone(),
            preview_label: Some(truncate_label(&session.title, 36)),
        }),
        drop: Some(DropSpec {
            channel: CHANNEL.into(),
            service: SERVICE.into(),
            plugin_id: ID.into(),
            action_id: "reorder_pinned_thread".into(),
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

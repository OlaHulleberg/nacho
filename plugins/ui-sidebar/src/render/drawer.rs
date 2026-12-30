use super::*;
use nacho_contracts::ui::{DropdownTriggerStyle, MenuPlacement, ScrollMode};

pub(super) fn rail(
    input: &ThreadListInput<'_>,
    top: Vec<UiNode>,
    footer: Vec<UiNode>,
    accounts: &ListAccountsRes,
    items: Vec<DropdownItem>,
) -> UiNode {
    let mut rows = vec![new_thread()];
    rows.extend(top);
    append_results(&mut rows, input);
    rows.extend(footer);
    let scroll = UiNode::Scroll {
        id: "sidebar-threads".into(),
        style: NodeStyle {
            flex_grow: Some(1),
            padding_x: Some(10),
            gap: Some(2),
            padding_y: None,
            ..thread_scroll_style()
        },
        mode: ScrollMode::Standard,
        on_near_start: None,
        on_near_end: None,
        children: rows,
    };
    let mut children = vec![search_bar(input), scroll];
    if let Some(undo) = &input.sidebar_ui.undo {
        let button = archive_undo(undo, input.sidebar_ui.archive_revision, input.now);
        children.push(nodes::boxed(
            NodeStyle {
                padding_x: Some(10),
                ..nodes::bar_style(44)
            },
            vec![
                nodes::label("Thread archived", TextSize::Sm, UiTone::Muted, false),
                button,
            ],
        ));
    }
    children.push(dock(input, accounts, items));
    nodes::boxed(
        NodeStyle {
            full_height: true,
            align: Some(Align::Stretch),
            bg: Some(SurfaceBg::Panel),
            ..Default::default()
        },
        children,
    )
}

fn identity(input: &ThreadListInput<'_>, accounts: &ListAccountsRes) -> UiNode {
    let (title, subtitle, tone) = profile::profile_summary(input.runtimes, accounts);
    let mut labels = vec![nodes::truncated_label(
        title,
        TextSize::Base,
        UiTone::Default,
        true,
    )];
    if !subtitle.trim().is_empty() {
        labels.push(status_row(subtitle, tone));
    }
    UiNode::Clickable {
        id: "rail-settings".into(),
        style: NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            height: Some(56),
            padding_x: Some(10),
            gap: Some(12),
            radius: Some(10),
            ..Default::default()
        },
        active: false,
        service: "service.ui.shell".into(),
        plugin_id: ID.into(),
        action_id: "set_view".into(),
        payload: json!({"view":"settings","tab":"__index"}),
        children: vec![
            UiNode::Avatar {
                asset: "nacho-logo".into(),
                size: Some(30),
                rounded: Some(8),
            },
            nodes::boxed(
                NodeStyle {
                    flex_grow: Some(1),
                    ..Default::default()
                },
                labels,
            ),
            nodes::icon("settings", 19, UiTone::Muted),
        ],
        context_menu: Vec::new(),
    }
}

fn status_row(subtitle: String, tone: UiTone) -> UiNode {
    let sub_tone = if matches!(tone, UiTone::Danger | UiTone::Warning) {
        tone
    } else {
        UiTone::Muted
    };
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            gap: Some(6),
            overflow: Some(OverflowMode::Hidden),
            ..Default::default()
        },
        vec![
            UiNode::StatusDot {
                tone,
                size: Some(5),
            },
            nodes::truncated_label(subtitle, TextSize::Xs, sub_tone, false),
        ],
    )
}

fn dock(
    input: &ThreadListInput<'_>,
    accounts: &ListAccountsRes,
    items: Vec<DropdownItem>,
) -> UiNode {
    let more = menu(
        "rail-more".into(),
        "More",
        ButtonVariant::Ghost,
        MenuPlacement::Top,
        items,
    );
    nodes::boxed(
        NodeStyle {
            padding_x: Some(10),
            padding_y: Some(4),
            border: Some(BorderSide::Top),
            ..Default::default()
        },
        vec![more, identity(input, accounts)],
    )
}

fn search_bar(input: &ThreadListInput<'_>) -> UiNode {
    let field = navigation::search_field(
        input.studio,
        input.sidebar_ui,
        navigation::SearchField::Drawer,
    );
    let action = if input.studio.search_query.is_empty() {
        Action::new("rail-close", "client.pane", "close")
            .icon("x")
            .tooltip("Close sidebar")
            .variant(ButtonVariant::Icon)
            .payload(json!({}))
            .build()
    } else {
        navigation::clear_button()
    };
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            height: Some(60),
            padding_x: Some(10),
            gap: Some(6),
            ..Default::default()
        },
        vec![field, action],
    )
}

fn new_thread() -> UiNode {
    UiNode::Clickable {
        id: "rail-new-thread".into(),
        style: NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            height: Some(46),
            padding_x: Some(10),
            gap: Some(12),
            radius: Some(10),
            ..Default::default()
        },
        active: false,
        service: SERVICE.into(),
        plugin_id: ID.into(),
        action_id: "new_thread".into(),
        payload: json!({}),
        children: vec![
            nodes::icon("square-pen", 18, UiTone::Default),
            nodes::label("New thread", TextSize::Base, UiTone::Default, true),
        ],
        context_menu: Vec::new(),
    }
}

fn append_results(rows: &mut Vec<UiNode>, input: &ThreadListInput<'_>) {
    let by_id = index_sessions(input.sessions);
    let running = expand_running_to_roots(&by_id, input.running_ids);
    let child_counts = BTreeMap::new();
    let meta = build_thread_meta(input, &by_id, &child_counts, &running);
    let query = input.query();
    let (pinned, threads) =
        pins::active_threads(input.sessions, input.projects, &query, input.sidebar_ui);
    let archived = archived_threads(input, &query);
    rows.extend(super::zone_filter(input));
    let start = rows.len();
    if !pinned.is_empty() {
        rows.push(heading("Pinned"));
        rows.extend(pinned.into_iter().map(|s| thread(&meta, s, true)));
    }
    if !threads.is_empty() {
        rows.push(heading("Threads"));
        rows.extend(threads.into_iter().map(|s| thread(&meta, s, false)));
    }
    if !archived.is_empty() {
        let searching = !query.is_empty();
        let open = input.sidebar_ui.archived_open;
        let mut section = vec![if searching {
            heading("Archived")
        } else {
            nodes::boxed(
                nodes::bar_style(44),
                vec![archived_toggle_bar(archived.len(), open)],
            )
        }];
        if searching || open {
            section.extend(archived.into_iter().map(|s| thread(&meta, s, false)));
        }
        rows.push(archive_section(searching || open, section));
    }
    if !query.is_empty() {
        let mut matches = input
            .projects
            .projects
            .iter()
            .filter(|p| p.name.to_lowercase().contains(&query))
            .peekable();
        if matches.peek().is_some() {
            rows.push(heading("Workspaces"));
            rows.extend(matches.map(|p| search::Match::Workspace(p).row(false, input.now)));
        }
    }
    if rows.len() == start {
        rows.extend(empty_threads(&query));
    }
}

fn heading(label: &str) -> UiNode {
    nodes::boxed(
        NodeStyle {
            height: Some(36),
            padding_x: Some(10),
            justify: Some(Justify::Center),
            ..Default::default()
        },
        vec![nodes::label(label, TextSize::Sm, UiTone::Muted, true)],
    )
}

fn thread_title(meta: &ThreadMeta<'_>, session: &SessionMeta) -> Vec<UiNode> {
    let activity = meta.activity.sessions.get(&session.id);
    let (title, motion) = title_presentation(session, activity, UiTone::Accent);
    let title = title.replace(['\r', '\n'], " ");
    let title = if title.trim().is_empty() {
        "Untitled thread"
    } else {
        title.trim()
    };
    let title = nodes::truncated_label(title, TextSize::Base, UiTone::Default, false);
    let mut children = vec![navigation::thread_heading(&session.id, title, motion)];
    if meta.running_ids.contains(&session.id) {
        children.push(UiNode::Spinner {
            label: None,
            size: Some(14),
        });
    }
    children
}

fn thread(meta: &ThreadMeta<'_>, session: &SessionMeta, pinned: bool) -> UiNode {
    let selected = selected_thread(meta, session);
    let children = thread_title(meta, session);
    let items = thread_context_menu(session, meta.can_regenerate_title, pinned, true);
    let select = UiNode::Clickable {
        id: format!("thread-{}", session.id),
        style: NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            height: Some(44),
            flex_grow: Some(1),
            padding_x: Some(10),
            gap: Some(6),
            radius: Some(10),
            bg: Some(SurfaceBg::Transparent),
            ..pins::drag_style(session, pinned)
        },
        active: selected,
        service: "service.ui.shell".into(),
        plugin_id: ID.into(),
        action_id: "select_session".into(),
        payload: json!({"session_id":session.id}),
        children,
        context_menu: items.clone(),
    };
    nodes::boxed(
        NodeStyle {
            key: Some(format!("sidebar-thread-{}", session.id)),
            exit: Some(thread_exit()),
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            height: Some(44),
            bg: selected.then_some(SurfaceBg::Hover),
            radius: Some(10),
            ..Default::default()
        },
        vec![
            select,
            menu(
                format!("thread-menu-{}", session.id),
                "Thread actions",
                ButtonVariant::Icon,
                MenuPlacement::Bottom,
                items,
            ),
        ],
    )
}

fn menu(
    id: String,
    label: &str,
    variant: ButtonVariant,
    placement: MenuPlacement,
    items: Vec<DropdownItem>,
) -> UiNode {
    UiNode::Dropdown {
        id,
        label: label.into(),
        subtitle: None,
        icon: Some("ellipsis".into()),
        avatar: None,
        status_tone: None,
        variant,
        trigger_style: DropdownTriggerStyle::Default,
        placement,
        menu_animation: None,
        items,
        side_panel: None,
        search_placeholder: None,
        header_action: None,
        rail_actions: Vec::new(),
        on_open_action: None,
    }
}

use super::*;
use nacho_contracts::ui::UiActionTarget;

pub(super) async fn updates<H: Host>(host: &H) -> u64 {
    host.call(services::PLUGIN_REPOS, "get_state", Value::Null)
        .await
        .ok()
        .and_then(|v| v["updates_available"].as_u64())
        .unwrap_or_default()
}

pub(crate) fn apply_titles(studio: &StudioState, sessions: &mut [SessionMeta]) {
    let Some(names) = studio.preferences.get("thread_titles") else {
        return;
    };
    for session in sessions {
        if let Some(title) = names[&session.id].as_str() {
            session.title = title.into();
        }
    }
}

fn destination(id: &str, label: &str, icon: &str, action: &str, payload: Value) -> UiNode {
    UiNode::ListItem {
        id: format!("rail-{id}"),
        title: label.into(),
        icon: Some(icon.into()),
        subtitle: None,
        trailing: None,
        badge: None,
        active: false,
        service: SERVICE.into(),
        plugin_id: ID.into(),
        action_id: action.into(),
        payload,
    }
}

pub(super) fn shortcuts() -> UiNode {
    let mut new_thread = destination("new-thread", "New thread", "square-pen", "new_thread", Value::Null);
    if let UiNode::ListItem { trailing, .. } = &mut new_thread {
        *trailing = Some("Ctrl+N".into());
    }
    let new_thread_card = nodes::boxed(
        NodeStyle {
            bg: Some(SurfaceBg::Card),
            border: Some(BorderSide::All),
            radius: Some(9),
            ..Default::default()
        },
        vec![new_thread],
    );
    let mut search = destination("search", "Search", "search", "open_search", Value::Null);
    if let UiNode::ListItem { trailing, .. } = &mut search {
        *trailing = Some("Ctrl+K".into());
    }
    nodes::boxed(
        NodeStyle {
            padding_x: Some(9),
            padding_y: Some(10),
            gap: Some(4),
            ..Default::default()
        },
        vec![new_thread_card, search],
    )
}

pub(super) fn destinations(studio: &StudioState, count: u64) -> UiNode {
    let mut rows = vec![];
    for (icon, label, view, tab) in [
        ("cpu", "Agents & compute", "settings", "agents"),
        ("puzzle", "Plugins", "plugins", ""),
        ("sliders-horizontal", "Settings", "settings", "appearance"),
    ] {
        let payload = json!({"view":view,"tab":tab});
        if !studio.sidebar_open {
            rows.push(
                Action::new(&format!("compact-{icon}"), "service.ui.shell", "set_view")
                    .icon(icon)
                    .tooltip(label)
                    .variant(ButtonVariant::Icon)
                    .payload(payload)
                    .build(),
            );
            continue;
        }
        let mut row = destination(icon, label, icon, "set_view", payload);
        if let UiNode::ListItem {
            service,
            badge,
            active,
            ..
        } = &mut row
        {
            *service = "service.ui.shell".into();
            *active = studio.active_view == view && (tab.is_empty() || studio.settings_tab == tab);
            if count > 0 && view == "plugins" {
                *badge = Some(count.to_string());
            }
        }
        rows.push(row);
    }
    destination_group(studio, rows)
}

fn destination_group(studio: &StudioState, mut rows: Vec<UiNode>) -> UiNode {
    let theme = Action::new("sidebar-theme", "service.ui.theme", "toggle_mode")
        .icon(if studio.is_dark() { "sun" } else { "moon" })
        .tooltip(if studio.is_dark() {
            "Switch to Day"
        } else {
            "Switch to Night"
        })
        .variant(ButtonVariant::Icon)
        .build();
    if studio.sidebar_open
        && let Some(last) = rows.pop()
    {
        rows.push(nodes::row(
            4,
            vec![
                nodes::boxed(
                    NodeStyle {
                        flex_grow: Some(1),
                        ..Default::default()
                    },
                    vec![last],
                ),
                theme,
            ],
        ));
    } else {
        rows.push(theme);
    }
    nodes::boxed(
        NodeStyle {
            padding_x: Some(if studio.sidebar_open { 9 } else { 6 }),
            padding_y: Some(8),
            gap: Some(2),
            border: Some(BorderSide::Top),
            ..Default::default()
        },
        rows,
    )
}

pub(super) fn grouped(
    input: &ThreadListInput<'_>,
    meta: &ThreadMeta<'_>,
    sessions: &[&SessionMeta],
) -> Vec<UiNode> {
    let mut rows = vec![group_header(
        "Projects",
        Action::new(
            "rail-project-switch",
            "service.ui.conversation",
            "set_settings_tab",
        )
        .icon("plus")
        .tooltip("Manage workspaces")
        .variant(ButtonVariant::CompactIcon)
        .payload(json!({"tab":"workspaces"}))
        .build(),
    )];
    let projects = input.projects;
    let mut groups = BTreeMap::<&str, Vec<&SessionMeta>>::new();
    for session in sessions {
        let id = projects
            .assignments
            .get(&session.id)
            .map(String::as_str)
            .unwrap_or_default();
        groups.entry(id).or_default().push(session);
    }
    for project in &projects.projects {
        let id = &project.id;
        let open = !input.sidebar_ui.collapsed.contains(id);
        rows.push(project_header(
            project,
            open,
            projects.active.as_ref() == Some(id),
        ));
        if open && let Some(group) = groups.get(id.as_str()) {
            rows.extend(group.iter().map(|s| thread_card(meta, s)));
        }
    }
    rows.push(group_header("Without a workspace", start("")));
    if let Some(group) = groups.get("") {
        rows.extend(group.iter().map(|s| thread_card(meta, s)));
    }
    if sessions.is_empty() {
        rows.extend(empty_threads(""));
    }
    rows
}

fn start(id: &str) -> UiNode {
    Action::new(&format!("start-in-{id}"), SERVICE, "new_thread")
        .icon("plus")
        .tooltip(if id.is_empty() {
            "New thread without a workspace"
        } else {
            "New thread in project"
        })
        .variant(ButtonVariant::CompactIcon)
        .payload(json!({"project_id":id}))
        .build()
}

fn group_header(title: &str, action: UiNode) -> UiNode {
    nodes::boxed(
        NodeStyle {
            padding_x: Some(6),
            ..nodes::bar_style(32)
        },
        vec![nodes::label(title, TextSize::Xs, UiTone::Muted, false), action],
    )
}

pub(super) fn thread_heading(title: UiNode, selected: bool) -> UiNode {
    if !selected {
        return title;
    }
    let indicator = nodes::boxed(
        NodeStyle {
            width: Some(3),
            height: Some(16),
            radius: Some(2),
            bg: Some(SurfaceBg::Accent),
            ..Default::default()
        },
        vec![],
    );
    nodes::row(6, vec![indicator, title])
}

pub(super) async fn modal<H: Host>(host: &H, studio: &StudioState, ui: &SidebarUiState) -> UiNode {
    let mut sessions = load_sessions(host).await;
    apply_titles(studio, &mut sessions);
    let mut children = if let Some(id) = ui.rename.as_deref() {
        rename(&sessions, id)
    } else {
        results(studio, &sessions, &projects::load(host).await)
    };
    children.push(
        Action::new("close-search", SERVICE, "close_modal")
            .icon("x")
            .tooltip("Close")
            .variant(ButtonVariant::Icon)
            .build(),
    );
    let dismiss = UiActionTarget {
        service: SERVICE.into(),
        plugin_id: ID.into(),
        action_id: "close_modal".into(),
        payload: Value::Null,
    };
    UiNode::Overlay {
        id: "thread-dialog".into(),
        dim_backdrop: true,
        dismiss: Some(dismiss),
        children: vec![nodes::boxed(
            NodeStyle {
                width: Some(510),
                max_height_pct: Some(80),
                gap: Some(12),
                padding_x: Some(18),
                padding_y: Some(16),
                radius: Some(16),
                bg: Some(SurfaceBg::Card),
                border: Some(BorderSide::All),
                ..Default::default()
            },
            children,
        )],
    }
}

fn results(studio: &StudioState, sessions: &[SessionMeta], projects: &ProjectView) -> Vec<UiNode> {
    let query = studio.search_query.to_lowercase();
    let mut rows: Vec<_> = sessions
        .iter()
        .filter(|s| !s.is_subagent() && matches(s, &query))
        .map(|s| {
            destination(
                &s.id,
                &s.title,
                "message-square",
                "pick_thread",
                json!({"session_id":s.id}),
            )
        })
        .collect();
    rows.extend(
        projects
            .projects
            .iter()
            .filter(|p| p.name.to_lowercase().contains(&query))
            .map(|p| {
                destination(
                    &format!("project-{}", p.id),
                    &p.name,
                    "folder",
                    "new_thread",
                    json!({"project_id":p.id}),
                )
            }),
    );
    if rows.is_empty() {
        rows.extend(empty_threads(&query));
    }
    let search = nodes::boxed(
        NodeStyle {
            change_action: Some("set_search".into()),
            ..Default::default()
        },
        vec![input("sidebar_search", &studio.search_query, "search_submit")],
    );
    vec![
        search,
        UiNode::Scroll {
            id: "thread-results".into(),
            style: NodeStyle {
                max_height_pct: Some(70),
                ..Default::default()
            },
            mode: Default::default(),
            on_near_start: None,
            on_near_end: None,
            children: rows,
        },
    ]
}

fn input(field: &str, value: &str, action: &str) -> UiNode {
    UiNode::TextInput {
        field_id: field.into(),
        placeholder: if action == "search_submit" {
            "Search threads and projects…"
        } else {
            "Thread title"
        }
        .into(),
        value: value.into(),
        icon: Some(
            if action == "search_submit" {
                "search"
            } else {
                "pencil"
            }
            .into(),
        ),
        shortcut_hint: None,
        masked: false,
        service: SERVICE.into(),
        plugin_id: ID.into(),
        submit_action: Some(action.into()),
    }
}

fn project_header(project: &nacho_contracts::projects::ProjectInfo, open: bool, active: bool) -> UiNode {
    let id = &project.id;
    let toggle = UiNode::Clickable {
        id: format!("rail-folder-{id}"),
        active: false,
        service: SERVICE.into(),
        plugin_id: ID.into(),
        action_id: "toggle_project".into(),
        payload: json!({"project_id":id}),
        context_menu: vec![],
        style: NodeStyle {
            flex_grow: Some(1),
            ..Default::default()
        },
        children: vec![nodes::row(
            6,
            vec![
                nodes::icon(
                    if open { "chevron-down" } else { "chevron-right" },
                    13,
                    UiTone::Muted,
                ),
                nodes::icon(
                    "folder",
                    14,
                    if active { UiTone::Accent } else { UiTone::Muted },
                ),
                nodes::label(
                    truncate_label(&project.name, 18),
                    TextSize::Sm,
                    UiTone::Default,
                    false,
                ),
            ],
        )],
    };
    nodes::boxed(
        NodeStyle {
            padding_x: Some(6),
            ..nodes::bar_style(30)
        },
        vec![toggle, start(id)],
    )
}

fn rename(sessions: &[SessionMeta], id: &str) -> Vec<UiNode> {
    let title = sessions
        .iter()
        .find(|s| s.id == id)
        .map_or("", |s| s.title.as_str());
    let field = format!("title-{id}");
    vec![
        nodes::label("Rename thread", TextSize::Lg, UiTone::Default, true),
        input(&field, title, "save_title"),
        UiNode::ActionButton {
            id: "save-title".into(),
            label: Some("Save".into()),
            icon: None,
            tooltip: None,
            variant: ButtonVariant::Primary,
            service: SERVICE.into(),
            plugin_id: ID.into(),
            action_id: "save_title".into(),
            payload: json!({}),
            field_ids: vec![field],
            disabled: false,
        },
    ]
}

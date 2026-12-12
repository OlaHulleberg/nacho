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

pub(super) fn action_bar(studio: &StudioState, ui: &SidebarUiState) -> UiNode {
    let mut children = vec![inline_search(studio, ui)];
    if !studio.search_query.is_empty() {
        children.push(
            Action::new("rail-search-clear", SERVICE, "clear_search")
                .icon("x")
                .tooltip("Clear search")
                .variant(ButtonVariant::CompactIcon)
                .build(),
        );
    }
    children.push(
        Action::new("rail-project-switch", "service.ui.shell", "set_view")
            .icon("folder")
            .tooltip("Projects")
            .variant(ButtonVariant::Icon)
            .payload(json!({ "view": "settings", "tab": "workspaces" }))
            .build(),
    );
    children.push(
        Action::new("rail-new-thread", SERVICE, "new_thread")
            .icon("square-pen")
            .tooltip("New thread (Ctrl+N)")
            .variant(ButtonVariant::Icon)
            .payload(json!({}))
            .build(),
    );
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            padding_x: Some(8),
            padding_y: Some(6),
            gap: Some(4),
            ..Default::default()
        },
        children,
    )
}

pub(super) fn customize_button(studio: &StudioState, updates: u64) -> UiNode {
    let item = UiNode::ListItem {
        id: "rail-customize".into(),
        title: "Customize".into(),
        icon: Some("puzzle".into()),
        subtitle: None,
        trailing: None,
        badge: (updates > 0).then(|| updates.to_string()),
        active: studio.active_view == "plugins",
        service: "service.ui.shell".into(),
        plugin_id: ID.into(),
        action_id: "set_view".into(),
        payload: json!({ "view": "plugins" }),
    };
    nodes::boxed(
        NodeStyle {
            padding_x: Some(8),
            padding_y: Some(2),
            ..Default::default()
        },
        vec![item],
    )
}

fn inline_search(studio: &StudioState, ui: &SidebarUiState) -> UiNode {
    nodes::boxed(
        NodeStyle {
            flex_grow: Some(1),
            change_action: Some("set_search".into()),
            ..Default::default()
        },
        vec![UiNode::TextInput {
            field_id: search_field_id(ui),
            placeholder: "Search".into(),
            value: studio.search_query.clone(),
            icon: Some("search".into()),
            shortcut_hint: None,
            masked: false,
            service: SERVICE.into(),
            plugin_id: ID.into(),
            submit_action: Some("search_submit".into()),
        }],
    )
}

fn search_field_id(ui: &SidebarUiState) -> String {
    if ui.search_epoch == 0 {
        "sidebar_inline_search".to_owned()
    } else {
        format!("sidebar_inline_search_{}", ui.search_epoch)
    }
}

pub(super) fn thread_heading(title: UiNode, selected: bool) -> UiNode {
    let mut children = Vec::new();
    if selected {
        children.push(nodes::boxed(
            NodeStyle {
                width: Some(3),
                height: Some(16),
                radius: Some(2),
                bg: Some(SurfaceBg::Accent),
                ..Default::default()
            },
            vec![],
        ));
    }
    children.push(title);
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            gap: Some(6),
            flex_grow: Some(1),
            overflow: Some(OverflowMode::Hidden),
            ..Default::default()
        },
        children,
    )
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
        .filter(|s| {
            !s.is_subagent() && matches_thread(s, projects.project_name_for(&s.id), &query)
        })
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
            loading: false,
        },
    ]
}

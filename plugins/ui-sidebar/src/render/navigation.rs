use super::*;
use nacho_contracts::ui::UiActionTarget;

pub(super) async fn updates<H: Host>(host: &H) -> u64 {
    match host
        .call(services::PLUGIN_REPOS, "summary", Value::Null)
        .await
    {
        Ok(v) => v["updates_available"].as_u64().unwrap_or_default(),
        Err(err) if is_unknown_method(&err) => host
            .call(services::PLUGIN_REPOS, "get_state", Value::Null)
            .await
            .ok()
            .and_then(|v| v["updates_available"].as_u64())
            .unwrap_or_default(),
        Err(_) => 0,
    }
}

fn is_unknown_method(err: &HostError) -> bool {
    matches!(err.code.as_str(), "unknown_method" | "unknown")
        || err.message.contains("unknown_method")
        || err.message.contains("unsupported call")
}

pub(super) fn search_button() -> UiNode {
    Action::new("rail-search", SERVICE, "open_search")
        .icon("search")
        .tooltip("Search threads and workspaces (Ctrl+K)")
        .variant(ButtonVariant::Icon)
        .build()
}

pub(super) fn workspaces_button() -> UiNode {
    Action::new("rail-project-switch", "service.ui.shell", "set_view")
        .icon("folder")
        .tooltip("Workspaces")
        .variant(ButtonVariant::Icon)
        .payload(json!({ "view": "settings", "tab": "workspaces" }))
        .build()
}

pub(super) fn new_thread_button() -> UiNode {
    Action::new("rail-new-thread", SERVICE, "new_thread")
        .icon("square-pen")
        .tooltip("New thread (Ctrl+N)")
        .variant(ButtonVariant::Icon)
        .payload(json!({}))
        .build()
}

pub(super) fn clear_button() -> UiNode {
    Action::new("rail-search-clear", SERVICE, "clear_search")
        .label("Clear")
        .tooltip("Clear search")
        .variant(ButtonVariant::Ghost)
        .build()
}

pub(super) fn action_bar(studio: &StudioState, ui: &SidebarUiState) -> UiNode {
    let mut children = vec![search_field(studio, ui, SearchField::Inline)];
    if !studio.search_query.is_empty() && !ui.search_open {
        children.push(clear_button());
    } else {
        children.push(search_button());
    }
    children.extend([workspaces_button(), new_thread_button()]);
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

pub(super) enum SearchField {
    Inline,
    Drawer,
    Modal,
}

pub(super) fn search_field(studio: &StudioState, ui: &SidebarUiState, mode: SearchField) -> UiNode {
    let (name, placeholder) = match mode {
        SearchField::Inline => ("sidebar_inline_search", "Search"),
        SearchField::Drawer => ("sidebar_drawer_search", "Search threads"),
        SearchField::Modal => ("sidebar_search", "Search threads and workspaces"),
    };
    let field = if ui.search_epoch == 0 {
        name.to_owned()
    } else {
        format!("{name}_{}", ui.search_epoch)
    };
    nodes::boxed(
        NodeStyle {
            flex_grow: (!matches!(mode, SearchField::Modal)).then_some(1),
            change_action: Some("set_search".into()),
            ..Default::default()
        },
        vec![UiNode::TextInput {
            field_id: field,
            placeholder: placeholder.into(),
            value: studio.search_query.clone(),
            icon: (!matches!(mode, SearchField::Inline)).then(|| "search".into()),
            shortcut_hint: None,
            masked: false,
            service: SERVICE.into(),
            plugin_id: ID.into(),
            submit_action: Some("search_submit".into()),
        }],
    )
}

pub(super) fn thread_heading(
    id: &str,
    title: UiNode,
    text_motion: Option<Box<TextMotion>>,
) -> UiNode {
    let children = vec![nodes::boxed(
        NodeStyle {
            key: Some(format!("sidebar-title-{id}")),
            text_motion,
            flex_grow: Some(1),
            overflow: Some(OverflowMode::Hidden),
            ..Default::default()
        },
        vec![title],
    )];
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

pub(super) fn modal(
    studio: &StudioState,
    ui: &SidebarUiState,
    sessions: &[SessionMeta],
    projects: &ProjectView,
) -> UiNode {
    let title = if ui.rename.is_some() {
        "Rename thread"
    } else {
        "Threads and workspaces"
    };
    let close = Action::new("close-search", SERVICE, "close_modal")
        .icon("x")
        .tooltip("Close")
        .variant(ButtonVariant::Icon)
        .build();
    let mut children = vec![nodes::boxed(
        nodes::bar_style(32),
        vec![
            nodes::label(title, TextSize::Base, UiTone::Default, true),
            close,
        ],
    )];
    if let Some(id) = ui.rename.as_deref() {
        children.extend(rename(sessions, id, ui));
    } else {
        children.extend(search::results(studio, ui, sessions, projects));
    }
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
                padding_x: Some(16),
                padding_y: Some(16),
                radius: Some(14),
                bg: Some(SurfaceBg::Card),
                border: Some(BorderSide::All),
                ..Default::default()
            },
            children,
        )],
    }
}

pub(super) fn sign_out_modal(pending: &state::PendingSignOut) -> UiNode {
    let title = format!("Sign out of {}?", pending.label);
    let body = sign_out_body(pending);
    let close = Action::new("close-signout-confirm", SERVICE, "cancel_sign_out")
        .icon("x")
        .tooltip("Close")
        .variant(ButtonVariant::Icon)
        .build();
    let actions = nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            justify: Some(Justify::End),
            gap: Some(8),
            ..Default::default()
        },
        vec![
            Action::new("cancel-signout-confirm", SERVICE, "cancel_sign_out")
                .label("Cancel")
                .variant(ButtonVariant::Ghost)
                .build(),
            Action::new("confirm-signout-btn", SERVICE, "confirm_sign_out")
                .label("Sign out")
                .icon("log-out")
                .variant(ButtonVariant::Danger)
                .build(),
        ],
    );
    let dismiss = UiActionTarget {
        service: SERVICE.into(),
        plugin_id: ID.into(),
        action_id: "cancel_sign_out".into(),
        payload: Value::Null,
    };
    UiNode::Overlay {
        id: "account-signout-dialog".into(),
        dim_backdrop: true,
        dismiss: Some(dismiss),
        children: vec![nodes::boxed(
            NodeStyle {
                width: Some(420),
                gap: Some(14),
                padding_x: Some(18),
                padding_y: Some(18),
                radius: Some(14),
                bg: Some(SurfaceBg::Card),
                border: Some(BorderSide::All),
                ..Default::default()
            },
            vec![
                nodes::boxed(
                    nodes::bar_style(28),
                    vec![
                        nodes::label(&title, TextSize::Base, UiTone::Default, true),
                        close,
                    ],
                ),
                nodes::label(&body, TextSize::Sm, UiTone::Muted, false),
                actions,
            ],
        )],
    }
}

fn sign_out_body(pending: &state::PendingSignOut) -> String {
    let subject = pending
        .identity
        .as_deref()
        .filter(|id| !id.trim().is_empty())
        .map_or_else(
            || format!("your {} account", pending.label),
            |id| format!("{} ({id})", pending.label),
        );
    format!(
        "This disconnects {subject} from this device. Your cloud data and resources stay intact, and you can sign back in anytime."
    )
}

fn rename(sessions: &[SessionMeta], id: &str, ui: &SidebarUiState) -> Vec<UiNode> {
    let title = sessions
        .iter()
        .find(|s| s.id == id)
        .map_or("", |s| s.title.as_str());
    let field = ui.title_field(id);
    let input = UiNode::TextInput {
        field_id: field.clone(),
        placeholder: "Thread title".into(),
        value: title.into(),
        icon: Some("pencil".into()),
        shortcut_hint: None,
        masked: false,
        service: SERVICE.into(),
        plugin_id: ID.into(),
        submit_action: Some("save_title".into()),
    };
    let cancel = Action::new("cancel-title", SERVICE, "close_modal")
        .label("Cancel")
        .build();
    let save = UiNode::ActionButton {
        hold_menu: Vec::new(),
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
    };
    let footer = nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            justify: Some(Justify::End),
            gap: Some(8),
            ..Default::default()
        },
        vec![cancel, save],
    );
    vec![input, footer]
}

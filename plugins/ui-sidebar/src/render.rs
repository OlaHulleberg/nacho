use nacho_contracts::services;
use nacho_contracts::session::{ListSessionsRes, SessionMeta};
use nacho_contracts::ui::{
    Align, Axis, BorderSide, ButtonVariant, Justify, NodeStyle, TextSize, UiNode, UiSlot,
    UiSurface, UiTone,
};
use serde_json::{Value, json};

use crate::api::PRIORITY;
use crate::host::{Host, HostError, call_json, encode};
use crate::manifest::{ID, SERVICE};
use crate::nodes::{self, Action, ListEntry};
use crate::projects::{self, ProjectView};
use crate::runtime::{self, RuntimeView};
use crate::state::{self, StudioState};

pub(crate) const SURFACE_ID: &str = "nacho.ui.sidebar.left-rail";

pub(crate) async fn render<H: Host>(host: &H) -> Result<Value, HostError> {
    let studio = state::load(host).await?;
    let root = if studio.sidebar_open {
        let sessions = load_sessions(host).await;
        let runtimes = runtime::load(host).await;
        let projects = projects::load(host).await;
        nodes::panel(vec![
            top_bar(),
            search(&studio),
            project_shelf(&projects),
            threads(&studio, &sessions, &runtimes),
            navigation(&studio),
            footer(&studio, &runtimes),
        ])
    } else {
        compact_rail(&studio)
    };
    encode(&UiSurface {
        id: SURFACE_ID.to_owned(),
        plugin_id: ID.to_owned(),
        service: SERVICE.to_owned(),
        slot: UiSlot::Named {
            name: "left_rail".to_owned(),
        },
        priority: PRIORITY,
        root,
    })
}

fn compact_rail(studio: &StudioState) -> UiNode {
    let expand_bar = nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            height: Some(46),
            align: Some(Align::Center),
            justify: Some(Justify::Center),
            border: Some(BorderSide::Bottom),
            ..NodeStyle::default()
        },
        vec![
            Action::new("rail-toggle", "service.ui.shell", "toggle_sidebar")
                .icon("panel-left")
                .variant(ButtonVariant::Icon)
                .build(),
        ],
    );
    let top_actions = nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            padding_y: Some(10),
            gap: Some(6),
            align: Some(Align::Center),
            ..NodeStyle::default()
        },
        vec![
            UiNode::Avatar {
                asset: "nacho-logo".to_owned(),
                size: Some(20),
                rounded: Some(5),
            },
            Action::new("rail-new-thread", SERVICE, "new_thread")
                .icon("square-pen")
                .variant(ButtonVariant::Icon)
                .build(),
        ],
    );
    let bottom = compact_bottom(studio);
    nodes::compact_panel(vec![expand_bar, top_actions, UiNode::Spacer, bottom])
}

fn compact_bottom(studio: &StudioState) -> UiNode {
    let nav_items = [
        ("nav-marketplace", "store", "marketplace"),
        ("nav-plugins", "puzzle", "plugins"),
        ("nav-settings", "sliders-horizontal", "settings"),
    ];
    let mut children = Vec::new();
    for (id, icon, view) in nav_items {
        let variant = if studio.active_view == view {
            ButtonVariant::Secondary
        } else {
            ButtonVariant::Icon
        };
        children.push(
            Action::new(id, "service.ui.shell", "set_view")
                .icon(icon)
                .variant(variant)
                .payload(json!({ "view": view }))
                .build(),
        );
    }
    let theme_icon = if studio.is_dark() { "sun" } else { "moon" };
    children.push(
        Action::new("rail-theme", "service.ui.theme", "toggle_mode")
            .icon(theme_icon)
            .variant(ButtonVariant::Icon)
            .build(),
    );
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            padding_y: Some(10),
            gap: Some(4),
            align: Some(Align::Center),
            border: Some(BorderSide::Top),
            ..NodeStyle::default()
        },
        children,
    )
}

async fn load_sessions<H: Host>(host: &H) -> Vec<SessionMeta> {
    call_json::<_, _, ListSessionsRes>(host, services::SESSION, "list_sessions", &Value::Null)
        .await
        .map_or_else(|_| Vec::new(), |response| response.sessions)
}

fn top_bar() -> UiNode {
    let brand = nodes::row(
        8,
        vec![
            UiNode::Avatar {
                asset: "nacho-logo".to_owned(),
                size: Some(18),
                rounded: Some(5),
            },
            nodes::label("Nacho", TextSize::Sm, UiTone::Default, true),
        ],
    );
    let new_btn = Action::new("rail-new-thread", SERVICE, "new_thread")
        .icon("square-pen")
        .variant(ButtonVariant::Icon)
        .build();
    let toggle = Action::new("rail-toggle", "service.ui.shell", "toggle_sidebar")
        .icon("panel-left")
        .variant(ButtonVariant::Icon)
        .build();
    let mut style = nodes::bar_style(46);
    style.padding_x = Some(12);
    style.border = Some(BorderSide::Bottom);
    nodes::boxed(style, vec![brand, nodes::row(2, vec![new_btn, toggle])])
}

fn search(studio: &StudioState) -> UiNode {
    let input = UiNode::TextInput {
        field_id: "sidebar_search".to_owned(),
        placeholder: "Search threads".to_owned(),
        value: studio.search_query.clone(),
        icon: Some("search".to_owned()),
        shortcut_hint: Some("Ctrl+K".to_owned()),
        masked: false,
        service: SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        submit_action: Some("set_search".to_owned()),
    };
    nodes::boxed(
        NodeStyle {
            padding_x: Some(10),
            padding_y: Some(8),
            ..NodeStyle::default()
        },
        vec![input],
    )
}

fn project_shelf(projects: &ProjectView) -> UiNode {
    let Some(project) = &projects.active else {
        return nodes::boxed(
            NodeStyle {
                padding_x: Some(12),
                padding_y: Some(6),
                ..NodeStyle::default()
            },
            vec![nodes::label(
                "No workspace yet",
                TextSize::Xs,
                UiTone::Muted,
                false,
            )],
        );
    };
    let mut items = vec![
        nodes::icon("folder", 13, UiTone::Muted),
        nodes::label(project.name.as_str(), TextSize::Sm, UiTone::Default, true),
    ];
    if let Some(branch) = &project.git_branch {
        items.push(UiNode::Badge {
            label: branch.clone(),
            tone: UiTone::Muted,
        });
    }
    let quick_new = Action::new("rail-project-new", SERVICE, "new_thread")
        .icon("plus")
        .variant(ButtonVariant::Icon)
        .build();
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            padding_x: Some(12),
            padding_y: Some(4),
            align: Some(Align::Center),
            justify: Some(Justify::Between),
            ..NodeStyle::default()
        },
        vec![nodes::row(6, items), quick_new],
    )
}

fn threads(studio: &StudioState, sessions: &[SessionMeta], runtimes: &RuntimeView) -> UiNode {
    let query = studio.search_query.to_lowercase();
    let matched: Vec<&SessionMeta> = sessions
        .iter()
        .filter(|session| matches(session, &query))
        .collect();
    let children = if matched.is_empty() {
        let copy = if query.is_empty() {
            "No threads yet"
        } else {
            "No matching threads"
        };
        vec![nodes::boxed(
            NodeStyle {
                padding_x: Some(10),
                padding_y: Some(8),
                ..NodeStyle::default()
            },
            vec![nodes::label(copy, TextSize::Xs, UiTone::Muted, false)],
        )]
    } else {
        matched
            .into_iter()
            .map(|session| thread_item(studio, session, runtimes))
            .collect()
    };
    UiNode::Scroll {
        id: "sidebar-threads".to_owned(),
        style: NodeStyle {
            axis: Axis::Vertical,
            flex_grow: Some(1),
            padding_x: Some(8),
            padding_y: Some(2),
            gap: Some(1),
            ..NodeStyle::default()
        },
        children,
    }
}

fn matches(session: &SessionMeta, query: &str) -> bool {
    query.is_empty()
        || session.title.to_lowercase().contains(query)
        || session.id.to_lowercase().contains(query)
}

fn thread_item(studio: &StudioState, session: &SessionMeta, runtimes: &RuntimeView) -> UiNode {
    let target = runtimes.target_for(&session.id);
    let icon = if session.parent_session_id.is_some() {
        "git-branch".to_owned()
    } else {
        runtime::icon(&target).to_owned()
    };
    let selected = studio.active_view == "chat"
        && studio.selected_session_id.as_deref() == Some(session.id.as_str());
    let entry = ListEntry::new(&format!("thread-{}", session.id), &session.title)
        .icon(&icon)
        .active(selected)
        .action(SERVICE, "select_session")
        .payload(json!({ "session_id": &session.id }))
        .build();
    let entry_wrap = nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        vec![entry],
    );
    let delete = Action::new(
        &format!("thread-del-{}", session.id),
        SERVICE,
        "delete_session",
    )
    .icon("x")
    .variant(ButtonVariant::Icon)
    .payload(json!({ "session_id": &session.id }))
    .build();
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            gap: Some(2),
            ..NodeStyle::default()
        },
        vec![entry_wrap, delete],
    )
}

fn navigation(studio: &StudioState) -> UiNode {
    let entries = [
        ("nav-marketplace", "Marketplace", "store", "marketplace"),
        ("nav-plugins", "Plugins", "puzzle", "plugins"),
        ("nav-settings", "Settings", "sliders-horizontal", "settings"),
    ];
    let items = entries
        .iter()
        .map(|(id, title, icon, view)| nav_entry(studio, id, title, icon, view))
        .collect();
    nodes::boxed(
        NodeStyle {
            padding_x: Some(8),
            padding_y: Some(8),
            gap: Some(1),
            border: Some(BorderSide::Top),
            ..NodeStyle::default()
        },
        items,
    )
}

fn nav_entry(studio: &StudioState, id: &str, title: &str, icon: &str, view: &str) -> UiNode {
    ListEntry::new(id, title)
        .icon(icon)
        .active(studio.active_view == view)
        .action("service.ui.shell", "set_view")
        .payload(json!({ "view": view }))
        .build()
}

fn footer(studio: &StudioState, runtimes: &RuntimeView) -> UiNode {
    let target = runtimes.default_target();
    let status = nodes::row(
        6,
        vec![
            UiNode::StatusDot {
                tone: runtime::status_tone(&runtimes.list.onboarding, &target),
                size: Some(6),
            },
            nodes::label(
                runtime::footer_label(&runtimes.list.onboarding, &target),
                TextSize::Xs,
                UiTone::Muted,
                false,
            ),
        ],
    );
    let icon = if studio.is_dark() { "sun" } else { "moon" };
    let toggle = Action::new("rail-theme", "service.ui.theme", "toggle_mode")
        .icon(icon)
        .variant(ButtonVariant::Icon)
        .build();
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            height: Some(38),
            padding_x: Some(12),
            border: Some(BorderSide::Top),
            align: Some(Align::Center),
            justify: Some(Justify::Between),
            ..NodeStyle::default()
        },
        vec![status, toggle],
    )
}

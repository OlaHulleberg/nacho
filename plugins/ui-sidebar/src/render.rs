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
    let sessions = load_sessions(host).await;
    let runtimes = runtime::load(host).await;
    let projects = projects::load(host).await;
    let children = vec![
        top_bar(),
        new_thread(),
        navigation(&studio),
        search(&studio),
        project_header(&projects),
        threads(&studio, &sessions, &runtimes),
        footer(&studio, &runtimes),
    ];
    encode(&UiSurface {
        id: SURFACE_ID.to_owned(),
        plugin_id: ID.to_owned(),
        service: SERVICE.to_owned(),
        slot: UiSlot::Named {
            name: "left_rail".to_owned(),
        },
        priority: PRIORITY,
        root: nodes::panel(children),
    })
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
                size: Some(22),
                rounded: None,
            },
            nodes::label("Nacho", TextSize::Base, UiTone::Default, true),
        ],
    );
    let toggle = Action::new("rail-toggle", "service.ui.shell", "toggle_sidebar")
        .icon("panel-left")
        .variant(ButtonVariant::Icon)
        .build();
    let mut style = nodes::bar_style(48);
    style.padding_x = Some(12);
    nodes::boxed(style, vec![brand, toggle])
}

fn new_thread() -> UiNode {
    let button = Action::new("rail-new-thread", SERVICE, "new_thread")
        .icon("plus")
        .label("New Thread")
        .variant(ButtonVariant::Secondary)
        .build();
    let style = NodeStyle {
        padding_x: Some(12),
        padding_y: Some(8),
        ..NodeStyle::default()
    };
    nodes::boxed(style, vec![button])
}

fn navigation(studio: &StudioState) -> UiNode {
    let entries = [
        ("nav-marketplace", "Marketplace", "store", "marketplace"),
        ("nav-plugins", "Plugins", "puzzle", "plugins"),
        (
            "nav-settings",
            "Models & Cloud",
            "sliders-horizontal",
            "settings",
        ),
    ];
    let items = entries
        .iter()
        .map(|(id, title, icon, view)| nav_entry(studio, id, title, icon, view))
        .collect();
    let style = NodeStyle {
        padding_x: Some(8),
        gap: Some(2),
        ..NodeStyle::default()
    };
    nodes::boxed(style, items)
}

fn nav_entry(studio: &StudioState, id: &str, title: &str, icon: &str, view: &str) -> UiNode {
    ListEntry::new(id, title)
        .icon(icon)
        .active(studio.active_view == view)
        .action("service.ui.shell", "set_view")
        .payload(json!({ "view": view }))
        .build()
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
    let style = NodeStyle {
        padding_x: Some(10),
        padding_y: Some(8),
        ..NodeStyle::default()
    };
    nodes::boxed(style, vec![input])
}

fn project_header(projects: &ProjectView) -> UiNode {
    let Some(project) = &projects.active else {
        return nodes::boxed(
            NodeStyle {
                padding_x: Some(12),
                padding_y: Some(4),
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
        nodes::label(project.name.as_str(), TextSize::Xs, UiTone::Default, true),
    ];
    if let Some(branch) = &project.git_branch {
        items.push(UiNode::Badge {
            label: branch.clone(),
            tone: UiTone::Accent,
        });
    }
    let style = NodeStyle {
        padding_x: Some(12),
        padding_y: Some(6),
        gap: Some(6),
        ..NodeStyle::default()
    };
    nodes::boxed(style, vec![nodes::row(6, items)])
}

fn threads(studio: &StudioState, sessions: &[SessionMeta], runtimes: &RuntimeView) -> UiNode {
    let query = studio.search_query.to_lowercase();
    let mut children = vec![nodes::label("Threads", TextSize::Xs, UiTone::Muted, false)];
    children.extend(
        sessions
            .iter()
            .filter(|session| matches(session, &query))
            .map(|session| thread_item(studio, session, runtimes)),
    );
    UiNode::Scroll {
        id: "sidebar-threads".to_owned(),
        style: NodeStyle {
            axis: Axis::Vertical,
            flex_grow: Some(1),
            padding_x: Some(8),
            gap: Some(4),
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
    let selected = studio.selected_session_id.as_deref() == Some(session.id.as_str());
    ListEntry::new(&format!("thread-{}", session.id), &session.title)
        .icon(&icon)
        .subtitle(Some(target.label.as_str()))
        .active(selected)
        .action(SERVICE, "select_session")
        .payload(json!({ "session_id": &session.id }))
        .build()
}

fn footer(studio: &StudioState, runtimes: &RuntimeView) -> UiNode {
    let target = runtimes.default_target();
    let status = nodes::row(
        6,
        vec![
            UiNode::StatusDot {
                tone: runtime::status_tone(&runtimes.list.onboarding, &target),
                size: None,
            },
            nodes::label(
                runtime::footer_label(&runtimes.list.onboarding, &target),
                TextSize::Xs,
                UiTone::Muted,
                false,
            ),
        ],
    );
    let gear = Action::new("rail-settings", "service.ui.shell", "set_view")
        .icon("settings")
        .variant(ButtonVariant::Icon)
        .payload(json!({ "view": "settings" }))
        .build();
    let icon = if studio.is_dark() { "sun" } else { "moon" };
    let toggle = Action::new("rail-theme", "service.ui.theme", "toggle_mode")
        .icon(icon)
        .variant(ButtonVariant::Icon)
        .build();
    let style = NodeStyle {
        axis: Axis::Horizontal,
        height: Some(42),
        padding_x: Some(10),
        border: Some(BorderSide::Top),
        align: Some(Align::Center),
        justify: Some(Justify::Between),
        ..NodeStyle::default()
    };
    nodes::boxed(style, vec![status, nodes::row(4, vec![gear, toggle])])
}
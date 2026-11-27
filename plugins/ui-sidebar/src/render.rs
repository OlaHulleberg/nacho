use nacho_contracts::runtime::{CloudOnboardingState, RuntimeTarget};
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
use crate::runtime::{self, RuntimeView};
use crate::state::{self, StudioState};

pub(crate) const SURFACE_ID: &str = "nacho.ui.sidebar.left-rail";
const CLOUD_SERVICE: &str = "service.runtime.cloudflare";
const CLOUD_PLUGIN: &str = "nacho.runtime.cloudflare";

pub(crate) async fn render<H: Host>(host: &H) -> Result<Value, HostError> {
    let studio = state::load(host).await?;
    let sessions: ListSessionsRes =
        call_json(host, services::SESSION, "list_sessions", &Value::Null).await?;
    let runtimes = runtime::load(host).await;
    let children = vec![
        top_bar(),
        new_session(),
        navigation(&studio),
        search(&studio),
        threads(&studio, &sessions.sessions, &runtimes),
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
            UiNode::Badge {
                label: "HARNESS".to_owned(),
                tone: UiTone::Muted,
            },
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

fn new_session() -> UiNode {
    let button = Action::new("rail-new-session", SERVICE, "new_session")
        .icon("plus")
        .label("New Session")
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
        ("nav-plugins", "Plugins", "puzzle", "plugins"),
        ("nav-marketplace", "Marketplace", "store", "marketplace"),
        ("nav-workspace", "Workspace", "folder", "files"),
    ];
    let items = entries
        .iter()
        .map(|(id, title, icon, drawer)| nav_entry(studio, id, title, icon, drawer))
        .collect();
    let style = NodeStyle {
        padding_x: Some(8),
        gap: Some(2),
        ..NodeStyle::default()
    };
    nodes::boxed(style, items)
}

fn nav_entry(studio: &StudioState, id: &str, title: &str, icon: &str, drawer: &str) -> UiNode {
    ListEntry::new(id, title)
        .icon(icon)
        .active(studio.drawer == *drawer)
        .action("service.ui.shell", "toggle_drawer")
        .payload(json!({ "drawer": drawer }))
        .build()
}

fn search(studio: &StudioState) -> UiNode {
    let input = UiNode::TextInput {
        field_id: "sidebar_search".to_owned(),
        placeholder: "Search".to_owned(),
        value: studio.search_query.clone(),
        icon: Some("search".to_owned()),
        shortcut_hint: Some("Ctrl+K".to_owned()),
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
    let icon = thread_icon(session, &target);
    let selected = studio.selected_session_id.as_deref() == Some(session.id.as_str());
    let entry = ListEntry::new(&format!("thread-{}", session.id), &session.title)
        .icon(&icon)
        .subtitle(Some(&target.label))
        .badge(session.parent_session_id.as_deref())
        .active(selected)
        .action(SERVICE, "select_session")
        .payload(json!({ "session_id": &session.id }));
    entry.build()
}

fn thread_icon(session: &SessionMeta, target: &RuntimeTarget) -> String {
    if session.parent_session_id.is_some() {
        "git-branch".to_owned()
    } else {
        runtime::icon(target).to_owned()
    }
}

fn footer(studio: &StudioState, runtimes: &RuntimeView) -> UiNode {
    let target = runtimes.default_target();
    let mut items = vec![
        status_dot(&runtimes.list.onboarding),
        nodes::label(
            runtime::footer_label(&runtimes.list.onboarding, &target),
            TextSize::Xs,
            UiTone::Muted,
            false,
        ),
    ];
    if matches!(runtimes.list.onboarding, CloudOnboardingState::Skipped) {
        items.push(connect_cloud());
    }
    let status = nodes::row(6, items);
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
    nodes::boxed(style, vec![status, nodes::row(4, vec![toggle])])
}

fn status_dot(onboarding: &CloudOnboardingState) -> UiNode {
    let tone = match onboarding {
        CloudOnboardingState::Connected { .. } | CloudOnboardingState::Skipped => UiTone::Success,
        _ => UiTone::Warning,
    };
    UiNode::StatusDot { tone, size: None }
}

fn connect_cloud() -> UiNode {
    Action::new("rail-connect-cloud", CLOUD_SERVICE, "reset_onboarding")
        .plugin_id(CLOUD_PLUGIN)
        .icon("cloud")
        .variant(ButtonVariant::Icon)
        .build()
}

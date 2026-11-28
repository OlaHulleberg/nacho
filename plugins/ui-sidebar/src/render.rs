use std::collections::{BTreeMap, BTreeSet};

use nacho_contracts::providers::ProviderStateRes;
use nacho_contracts::runtime::CloudOnboardingState;
use nacho_contracts::services;
use nacho_contracts::session::{ListSessionsRes, SessionMeta};
use nacho_contracts::tools::{TurnStatusReq, TurnStatusRes};
use nacho_contracts::ui::{
    Align, AnimationEasing, AnimationKind, AnimationSpec, Axis, BorderSide, ButtonVariant,
    DropdownItem, DropdownTriggerStyle, Justify, MenuDivider, MenuPlacement, NodeStyle, SurfaceBg,
    TextSize, UiNode, UiSlot, UiSurface, UiTone,
};
use serde_json::{Value, json};

use crate::api::PRIORITY;
use crate::host::{Host, HostError, call_json, encode};
use crate::manifest::{ID, SERVICE};
use crate::nodes::{self, Action};
use crate::projects::{self, ProjectView};
use crate::runtime::{self, RuntimeView};
use crate::state::{self, StudioState};

pub(crate) const SURFACE_ID: &str = "nacho.ui.sidebar.left-rail";

struct ThreadMeta<'a> {
    studio: &'a StudioState,
    runtimes: &'a RuntimeView,
    project_name: &'a str,
    provider_icon: Option<&'a str>,
    child_counts: &'a BTreeMap<String, usize>,
    running_ids: &'a BTreeSet<String>,
}

struct ThreadListInput<'a> {
    studio: &'a StudioState,
    sessions: &'a [SessionMeta],
    runtimes: &'a RuntimeView,
    projects: &'a ProjectView,
    provider_icon: Option<&'a str>,
    running_ids: &'a BTreeSet<String>,
}

pub(crate) async fn render<H: Host>(host: &H) -> Result<Value, HostError> {
    let studio = state::load(host).await?;
    let runtimes = runtime::load(host).await;
    let root = if studio.sidebar_open {
        let sessions = load_sessions(host).await;
        let projects = projects::load(host).await;
        let provider_icon = load_provider_icon(host).await;
        let running_ids = load_running_sessions(host, &sessions).await;
        let list_input = ThreadListInput {
            studio: &studio,
            sessions: &sessions,
            runtimes: &runtimes,
            projects: &projects,
            provider_icon: provider_icon.as_deref(),
            running_ids: &running_ids,
        };
        nodes::panel(vec![
            top_bar(),
            search(&studio),
            project_shelf(&projects),
            threads(&list_input),
            profile_dock(&studio, &runtimes),
        ])
    } else {
        compact_rail(&studio, &runtimes)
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

fn compact_rail(studio: &StudioState, runtimes: &RuntimeView) -> UiNode {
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
            Action::new("rail-new-thread", SERVICE, "new_thread")
                .icon("square-pen")
                .variant(ButtonVariant::Icon)
                .build(),
        ],
    );
    let bottom = nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            padding_y: Some(8),
            align: Some(Align::Center),
            border: Some(BorderSide::Top),
            ..NodeStyle::default()
        },
        vec![profile_menu(studio, runtimes, true)],
    );
    nodes::compact_panel(vec![expand_bar, top_actions, UiNode::Spacer, bottom])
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

async fn load_running_sessions<H: Host>(host: &H, sessions: &[SessionMeta]) -> BTreeSet<String> {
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

fn count_children(sessions: &[SessionMeta]) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    for session in sessions {
        if let Some(parent_id) = &session.parent_session_id {
            *counts.entry(parent_id.clone()).or_insert(0) += 1;
        }
    }
    counts
}

fn threads(input: &ThreadListInput<'_>) -> UiNode {
    let query = input.studio.search_query.to_lowercase();
    let matched: Vec<&SessionMeta> = input
        .sessions
        .iter()
        .filter(|session| matches(session, &query))
        .collect();
    let child_counts = count_children(input.sessions);
    let project_name = input
        .projects
        .active
        .as_ref()
        .map_or("No project", |project| project.name.as_str());
    let meta = ThreadMeta {
        studio: input.studio,
        runtimes: input.runtimes,
        project_name,
        provider_icon: input.provider_icon,
        child_counts: &child_counts,
        running_ids: input.running_ids,
    };
    let children = if matched.is_empty() {
        empty_threads(&query)
    } else {
        matched
            .into_iter()
            .map(|session| thread_card(&meta, session))
            .collect()
    };
    UiNode::Scroll {
        id: "sidebar-threads".to_owned(),
        style: NodeStyle {
            axis: Axis::Vertical,
            flex_grow: Some(1),
            padding_x: Some(8),
            padding_y: Some(6),
            gap: Some(6),
            ..NodeStyle::default()
        },
        children,
    }
}

fn empty_threads(query: &str) -> Vec<UiNode> {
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
}

fn matches(session: &SessionMeta, query: &str) -> bool {
    query.is_empty()
        || session.title.to_lowercase().contains(query)
        || session.id.to_lowercase().contains(query)
}

fn project_monogram(name: &str) -> String {
    let words: Vec<&str> = name
        .split(|c: char| !c.is_alphanumeric())
        .filter(|part| !part.is_empty())
        .collect();
    if words.len() >= 2 {
        let a = words[0].chars().next().unwrap_or('N');
        let b = words[1].chars().next().unwrap_or('O');
        return format!("{a}{b}").to_uppercase();
    }
    let chars: Vec<char> = words
        .first()
        .copied()
        .unwrap_or("NO")
        .chars()
        .collect();
    match chars.as_slice() {
        [] => "NO".to_owned(),
        [only] => only.to_uppercase().to_string(),
        [first, .., last] => format!("{first}{last}").to_uppercase(),
    }
}

fn project_badge(project_name: &str) -> UiNode {
    if project_name == "No project" {
        return nodes::icon("folder", 13, UiTone::Muted);
    }
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            height: Some(18),
            padding_x: Some(4),
            radius: Some(5),
            bg: Some(SurfaceBg::AccentSoft),
            align: Some(Align::Center),
            justify: Some(Justify::Center),
            ..NodeStyle::default()
        },
        vec![nodes::label(
            project_monogram(project_name),
            TextSize::Xs,
            UiTone::Accent,
            true,
        )],
    )
}

fn thread_card(meta: &ThreadMeta<'_>, session: &SessionMeta) -> UiNode {
    let selected = meta.studio.active_view == "chat"
        && meta.studio.selected_session_id.as_deref() == Some(session.id.as_str());
    let group_id = format!("thread-row-{}", session.id);
    let top_row = thread_card_top(meta, session, &group_id);
    let title = nodes::label(
        truncate_label(&session.title, 26),
        TextSize::Base,
        UiTone::Default,
        true,
    );
    let bottom_row = thread_card_bottom(meta, session);
    UiNode::Clickable {
        id: format!("thread-{}", session.id),
        style: NodeStyle {
            axis: Axis::Vertical,
            padding_x: Some(11),
            padding_y: Some(10),
            gap: Some(6),
            radius: Some(10),
            hover_group: Some(group_id),
            ..NodeStyle::default()
        },
        active: selected,
        service: SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "select_session".to_owned(),
        payload: json!({ "session_id": &session.id }),
        children: vec![top_row, title, bottom_row],
    }
}

fn thread_card_top(meta: &ThreadMeta<'_>, session: &SessionMeta, group_id: &str) -> UiNode {
    let left = nodes::row(
        6,
        vec![
            project_badge(meta.project_name),
            nodes::label(
                truncate_label(meta.project_name, 15),
                TextSize::Xs,
                UiTone::Muted,
                false,
            ),
        ],
    );
    let mut right_items = Vec::new();
    if meta.running_ids.contains(&session.id) {
        right_items.push(UiNode::Spinner {
            label: None,
            size: Some(12),
        });
        right_items.push(nodes::label("Working", TextSize::Xs, UiTone::Accent, true));
    } else if session.parent_session_id.is_some() {
        right_items.push(nodes::icon("git-branch", 11, UiTone::Muted));
        right_items.push(nodes::label("Fork", TextSize::Xs, UiTone::Muted, false));
    }
    right_items.push(delete_trigger(session, group_id));
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            height: Some(18),
            align: Some(Align::Center),
            justify: Some(Justify::Between),
            gap: Some(6),
            ..NodeStyle::default()
        },
        vec![left, nodes::row(5, right_items)],
    )
}

fn delete_trigger(session: &SessionMeta, group_id: &str) -> UiNode {
    let button = Action::new(
        &format!("thread-del-{}", session.id),
        SERVICE,
        "delete_session",
    )
    .icon("x")
    .variant(ButtonVariant::CompactIcon)
    .payload(json!({ "session_id": &session.id }))
    .build();
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            reveal_on_hover_group: Some(group_id.to_owned()),
            ..NodeStyle::default()
        },
        vec![button],
    )
}

fn thread_card_bottom(meta: &ThreadMeta<'_>, session: &SessionMeta) -> UiNode {
    let target = meta.runtimes.target_for(&session.id);
    let left = nodes::row(
        6,
        vec![
            nodes::icon(runtime::icon(&target), 13, UiTone::Muted),
            nodes::label(
                truncate_label(&target.label, 16),
                TextSize::Xs,
                UiTone::Muted,
                false,
            ),
        ],
    );
    let mut right_items = Vec::new();
    let child_count = meta.child_counts.get(&session.id).copied().unwrap_or(0);
    if child_count > 0 {
        right_items.push(nodes::icon("git-branch", 12, UiTone::Warning));
        right_items.push(nodes::label(
            format!("+{child_count}"),
            TextSize::Xs,
            UiTone::Warning,
            true,
        ));
    }
    if let Some(icon) = meta.provider_icon {
        right_items.push(nodes::icon(icon, 15, UiTone::Default));
    }
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            height: Some(18),
            align: Some(Align::Center),
            justify: Some(Justify::Between),
            gap: Some(6),
            ..NodeStyle::default()
        },
        vec![left, nodes::row(5, right_items)],
    )
}

fn truncate_label(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_owned();
    }
    let prefix: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{prefix}…")
}

fn profile_dock(studio: &StudioState, runtimes: &RuntimeView) -> UiNode {
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            padding_x: Some(8),
            padding_y: Some(8),
            border: Some(BorderSide::Top),
            ..NodeStyle::default()
        },
        vec![profile_menu(studio, runtimes, false)],
    )
}

fn profile_name(onboarding: &CloudOnboardingState) -> String {
    match onboarding {
        CloudOnboardingState::Connected { account } if !account.trim().is_empty() => {
            account.trim().to_owned()
        }
        _ => "Nacho Studio".to_owned(),
    }
}

fn profile_menu(studio: &StudioState, runtimes: &RuntimeView, compact: bool) -> UiNode {
    let target = runtimes.default_target();
    let subtitle = runtime::footer_label(&runtimes.list.onboarding, &target);
    let tone = runtime::status_tone(&runtimes.list.onboarding, &target);
    let label = if compact {
        String::new()
    } else {
        profile_name(&runtimes.list.onboarding)
    };
    UiNode::Dropdown {
        id: "sidebar-profile-menu".to_owned(),
        label,
        subtitle: (!compact).then_some(subtitle.clone()),
        icon: None,
        avatar: Some("nacho-logo".to_owned()),
        status_tone: Some(tone),
        variant: ButtonVariant::Ghost,
        trigger_style: DropdownTriggerStyle::Profile,
        placement: MenuPlacement::Top,
        menu_animation: Some(AnimationSpec {
            kind: AnimationKind::SlideUp,
            duration_ms: 130,
            easing: AnimationEasing::EaseOut,
            repeat: false,
        }),
        items: profile_menu_items(studio, &subtitle, runtime::icon(&target)),
    }
}

fn profile_menu_items(
    studio: &StudioState,
    runtime_label: &str,
    runtime_icon: &str,
) -> Vec<DropdownItem> {
    let mut items = studio_menu_items(studio);
    items.extend(preference_menu_items(studio, runtime_label, runtime_icon));
    items
}

fn studio_menu_items(studio: &StudioState) -> Vec<DropdownItem> {
    let entries = [
        (
            "nav-marketplace",
            "Marketplace",
            "Extensions & WASM plugins",
            "store",
            "marketplace",
        ),
        (
            "nav-plugins",
            "Plugins",
            "Installed modules & providers",
            "puzzle",
            "plugins",
        ),
        (
            "nav-settings",
            "Settings",
            "Models, runtimes & workspaces",
            "sliders-horizontal",
            "settings",
        ),
    ];
    entries
        .into_iter()
        .map(|(id, label, subtitle, icon, view)| {
            MenuItemSpec {
                id,
                label,
                subtitle: Some(subtitle),
                icon,
                group: Some("Studio"),
                separator_before: false,
                active: studio.active_view == view,
                service: "service.ui.shell",
                action_id: "set_view",
                payload: json!({ "view": view }),
            }
            .build()
        })
        .collect()
}

fn preference_menu_items(
    studio: &StudioState,
    runtime_label: &str,
    runtime_icon: &str,
) -> Vec<DropdownItem> {
    let (theme_label, theme_icon) = if studio.is_dark() {
        ("Light mode", "sun")
    } else {
        ("Dark mode", "moon")
    };
    vec![
        MenuItemSpec {
            id: "rail-theme",
            label: theme_label,
            subtitle: None,
            icon: theme_icon,
            group: Some("Preferences"),
            separator_before: true,
            active: false,
            service: "service.ui.theme",
            action_id: "toggle_mode",
            payload: Value::Null,
        }
        .build(),
        MenuItemSpec {
            id: "rail-runtime-settings",
            label: runtime_label,
            subtitle: Some("Execution runtime"),
            icon: runtime_icon,
            group: Some("Preferences"),
            separator_before: false,
            active: false,
            service: "service.ui.conversation",
            action_id: "set_settings_tab",
            payload: json!({ "tab": "runtimes" }),
        }
        .build(),
    ]
}

struct MenuItemSpec<'a> {
    id: &'a str,
    label: &'a str,
    subtitle: Option<&'a str>,
    icon: &'a str,
    group: Option<&'a str>,
    separator_before: bool,
    active: bool,
    service: &'a str,
    action_id: &'a str,
    payload: Value,
}

impl MenuItemSpec<'_> {
    fn build(self) -> DropdownItem {
        DropdownItem {
            id: self.id.to_owned(),
            label: self.label.to_owned(),
            subtitle: self.subtitle.map(str::to_owned),
            icon: Some(self.icon.to_owned()),
            badge: None,
            group: self.group.map(str::to_owned),
            group_icon: None,
            divider: if self.separator_before {
                MenuDivider::Before
            } else {
                MenuDivider::None
            },
            active: self.active,
            disabled: false,
            service: self.service.to_owned(),
            plugin_id: ID.to_owned(),
            action_id: self.action_id.to_owned(),
            payload: self.payload,
        }
    }
}

mod drawer;
mod footer;
mod icons;
pub(crate) mod navigation;
mod pins;
mod profile;
pub(crate) mod search;
use icons::ThreadIcons;

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use nacho_contracts::accounts::ListAccountsRes;
use nacho_contracts::providers::ProviderStateRes;
use nacho_contracts::services;
use nacho_contracts::session::{
    SessionMeta, TitleActivity, TitleActivityRes, TitlePhase, TitleSource,
};
use nacho_contracts::storage::{KvListReq, KvListRes};
use nacho_contracts::ui::{
    ActionMatch, Align, AnimationEasing, AnimationKind, AnimationSpec, Axis, BorderSide,
    ButtonVariant, DropdownItem, ExitKind, ExitMotion, Justify, LayoutTransition, MenuDivider,
    NodeStyle, OverflowMode, SurfaceBg, TextMotion, TextMotionKind, TextSize, UiClientContext,
    UiClientRequest, UiNode, UiSurface, UiTone, UiViewport, WindowRegion,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::api::PRIORITY;
use crate::host::{Host, HostError, call_json, decode, join2};
use crate::manifest::{ID, SERVICE};
use crate::nodes::{self, Action};
use crate::projects::{self, ProjectView};
use crate::runtime::{self, RuntimeView};
use crate::state::{self, SidebarUiState, StudioState};

pub(crate) const SURFACE_ID: &str = "nacho.ui.sidebar.left-rail";

struct ThreadMeta<'a> {
    show_zones: bool,
    studio: &'a StudioState,
    now: u64,
    runtimes: &'a RuntimeView,
    projects: &'a ProjectView,
    icons: &'a ThreadIcons,
    child_counts: &'a BTreeMap<String, usize>,
    running_ids: &'a BTreeSet<String>,
    activity: &'a TitleActivityRes,
    can_regenerate_title: bool,
    active_root_id: Option<&'a str>,
}

struct ThreadListInput<'a> {
    zones: &'a [nacho_contracts::permissions::ZoneGrants],
    drawer: bool,
    now: u64,
    studio: &'a StudioState,
    sidebar_ui: &'a SidebarUiState,
    sessions: &'a [SessionMeta],
    runtimes: &'a RuntimeView,
    projects: &'a ProjectView,
    icons: &'a ThreadIcons,
    running_ids: &'a BTreeSet<String>,
    activity: &'a TitleActivityRes,
    can_regenerate_title: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct ShellViewExt {
    id: String,
    title: String,
    #[serde(default)]
    subtitle: Option<String>,
    icon: String,
}

#[derive(Debug, Default, Deserialize)]
struct ShellExtRes {
    #[serde(default)]
    views: Vec<ShellViewExt>,
    #[serde(default)]
    slot_providers: Vec<footer::Provider>,
    #[serde(default)]
    slot_surfaces: Vec<Value>,
    #[serde(skip)]
    loaded: bool,
}

impl ShellExtRes {
    fn has_slot(&self, slot: &str) -> bool {
        !self.loaded
            || self.slot_providers.iter().any(|p| p.slot == slot)
            || self.slot_surfaces.iter().any(|s| s["slot"] == slot)
    }
}



struct ShellSlots {
    extensions: ShellExtRes,
    client_context: Option<UiClientContext>,
}

impl ShellSlots {
    fn request(&self, slot: &str) -> UiClientRequest<Value> {
        UiClientRequest {
            request: json!({ "slot": slot }),
            client_context: self.client_context.clone(),
        }
    }
}

pub(crate) fn uses_drawer(client: Option<&UiClientContext>) -> bool {
    matches!(
        client.map(|c| c.viewport),
        Some(UiViewport::Compact | UiViewport::Medium)
    )
}

pub(crate) async fn surface<H: Host>(host: &H, input: Value) -> Result<UiSurface, HostError> {
    let ((studio, (runtimes, accounts)), (extensions, sidebar_ui)) = join2(
        join2(state::load(host), join2(runtime::load(host), load_accounts(host))),
        join2(load_shell_views(host), state::load_sidebar_ui(host)),
    )
    .await;
    let studio = studio?;
    let slots = ShellSlots {
        extensions,
        client_context: decode(input["client_context"].clone())?,
    };
    let drawer = uses_drawer(slots.client_context.as_ref());
    let expanded = drawer || studio.sidebar_open;
    let needs_data = expanded || sidebar_ui.search_open || sidebar_ui.rename.is_some();
    let (mut root, sessions, projects) = if expanded {
        render_expanded(host, (&studio, &sidebar_ui, &runtimes, &accounts), (&slots, drawer)).await
    } else {
        let (sessions, projects) = load_compact_data(host, needs_data, &sidebar_ui).await;
        let compact_footer = footer::load(host, &slots, "sidebar_footer_compact").await;
        let dock = profile::dock(&studio, &runtimes, &accounts, &slots.extensions.views);
        (compact_rail(compact_footer, dock), sessions, projects)
    };
    attach_modal(&mut root, &studio, &sidebar_ui, &sessions, &projects);
    Ok(UiSurface {
        id: SURFACE_ID.to_owned(),
        plugin_id: ID.to_owned(),
        service: SERVICE.to_owned(),
        priority: PRIORITY,
        root,
    })
}


async fn load_compact_data<H: Host>(
    host: &H,
    needs_data: bool,
    sidebar_ui: &SidebarUiState,
) -> (Vec<SessionMeta>, ProjectView) {
    if !needs_data {
        return Default::default();
    }
    let (mut sessions, projects) = join2(load_sessions(host), projects::load(host)).await;
    let _ = filter_zones(host, sidebar_ui, &mut sessions).await;
    (sessions, projects)
}

async fn render_expanded<H: Host>(
    host: &H,
    (studio, sidebar_ui, runtimes, accounts): (
        &StudioState,
        &SidebarUiState,
        &RuntimeView,
        &ListAccountsRes,
    ),
    (slots, drawer): (&ShellSlots, bool),
) -> (UiNode, Vec<SessionMeta>, ProjectView) {
    let (
        ((mut sessions, projects), (icons, (can_regenerate_title, activity))),
        ((updates, running_kv), (zones, (top_ext, footer_ext))),
    ) = join2(
        join2(
            join2(load_sessions(host), projects::load(host)),
            join2(ThreadIcons::load(host, drawer), load_titles(host)),
        ),
        join2(
            join2(navigation::updates(host), load_running_kv(host)),
            join2(
                load_zones(host),
                join2(
                    load_optional_shell_slot(host, slots, "sidebar_top"),
                    footer::load(host, slots, "sidebar_footer"),
                ),
            ),
        ),
    )
    .await;
    apply_zone_filter(&zones, sidebar_ui, &mut sessions);
    let running_ids = match running_kv {
        Some(ids) => ids,
        None => load_running_sessions_fallback(host, &sessions).await,
    };
    let list_input = ThreadListInput {
        zones: &zones,
        drawer,
        now: host.now_ms(),
        studio,
        sidebar_ui,
        sessions: &sessions,
        runtimes,
        projects: &projects,
        icons: &icons,
        running_ids: &running_ids,
        activity: &activity,
        can_regenerate_title,
    };
    let root = expanded_rail(&list_input, updates, accounts, slots, (top_ext, footer_ext));
    (root, sessions, projects)
}

fn attach_modal(
    root: &mut UiNode,
    studio: &StudioState,
    sidebar_ui: &SidebarUiState,
    sessions: &[SessionMeta],
    projects: &ProjectView,
) {
    let UiNode::Box { children, .. } = root else {
        return;
    };
    if let Some(pending) = sidebar_ui.sign_out_confirm.as_ref() {
        children.push(navigation::sign_out_modal(pending));
    } else if sidebar_ui.search_open || sidebar_ui.rename.is_some() {
        children.push(navigation::modal(studio, sidebar_ui, sessions, projects));
    }
}

fn expanded_rail(
    input: &ThreadListInput<'_>,
    updates: u64,
    accounts: &ListAccountsRes,
    slots: &ShellSlots,
    (top_ext, footer_ext): (Vec<UiNode>, Vec<UiNode>),
) -> UiNode {
    let views = &slots.extensions.views;
    if input.drawer {
        let desktop = slots.client_context.as_ref().is_some_and(|client| {
            client.form_factor == nacho_contracts::ui::UiFormFactor::Desktop
        });
        let items = profile::drawer_items(input.studio, accounts, views, updates, desktop);
        return drawer::rail(input, top_ext, footer_ext, accounts, items);
    }
    let dock = profile::dock(input.studio, input.runtimes, accounts, views);
    let mut children = vec![top_bar()];
    children.extend(top_ext);
    children.push(navigation::action_bar(input.studio, input.sidebar_ui));
    children.push(navigation::customize_button(input.studio, updates));
    let by_id = index_sessions(input.sessions);
    let child_counts = count_running_subagents(input.sessions, &by_id, input.running_ids);
    let effective_running = expand_running_to_roots(&by_id, input.running_ids);
    let meta = build_thread_meta(input, &by_id, &child_counts, &effective_running);
    children.extend(zone_filter(input));
    children.push(threads(input, &meta));
    if let Some(archived) = archived_dock(input, &meta) {
        children.push(archived);
    }
    children.extend(footer_ext);
    children.push(dock);
    nodes::panel(children)
}

async fn load_optional_shell_slot<H: Host>(
    host: &H,
    slots: &ShellSlots,
    slot: &str,
) -> Vec<UiNode> {
    if !slots.extensions.has_slot(slot) {
        return Vec::new();
    }
    load_shell_slot(host, slots, slot).await
}

async fn load_shell_slot<H: Host>(host: &H, slots: &ShellSlots, slot: &str) -> Vec<UiNode> {
    let Ok(body) = serde_json::to_vec(&slots.request(slot)) else {
        return Vec::new();
    };
    host.call_slot(body).await.unwrap_or_default()
}

async fn load_shell_views<H: Host>(host: &H) -> ShellExtRes {
    match call_json::<_, _, ShellExtRes>(host, "service.ui.shell", "list_extensions", &Value::Null)
        .await
    {
        Ok(mut res) => {
            res.loaded = true;
            res
        }
        Err(_) => ShellExtRes::default(),
    }
}

async fn load_titles<H: Host>(host: &H) -> (bool, TitleActivityRes) {
    match call_json::<_, _, TitleActivityRes>(host, services::THREAD_TITLES, "activity", &Value::Null)
        .await
    {
        Ok(activity) => (true, activity),
        Err(error)
            if error.code == "service_not_found"
                || error.message.contains("not found")
                || error.code == "unknown_method" =>
        {
            Default::default()
        }
        Err(_) => (true, TitleActivityRes::default()),
    }
}

async fn load_accounts<H: Host>(host: &H) -> ListAccountsRes {
    call_json::<_, _, ListAccountsRes>(host, services::ACCOUNTS, "list", &Value::Null)
        .await
        .unwrap_or_default()
}

fn compact_rail(footer_ext: Vec<UiNode>, dock: UiNode) -> UiNode {
    let expand_bar = nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            height: Some(46),
            align: Some(Align::Center),
            justify: Some(Justify::Center),
            window_region: WindowRegion::Drag,
            ..NodeStyle::default()
        },
        vec![
            Action::new("rail-toggle", "service.ui.shell", "toggle_sidebar")
                .icon("panel-left")
                .tooltip("Expand sidebar")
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
            navigation::search_button(),
            navigation::workspaces_button(),
            navigation::new_thread_button(),
            Action::new("rail-customize", "service.ui.shell", "set_view")
                .icon("puzzle")
                .tooltip("Customize")
                .variant(ButtonVariant::Icon)
                .payload(json!({"view":"plugins"}))
                .build(),
        ],
    );
    let mut children = vec![expand_bar, top_actions, UiNode::Spacer];
    children.extend(footer_ext);
    children.push(dock);
    nodes::compact_panel(children)
}

pub(crate) fn compare_sessions_newest_first(left: &SessionMeta, right: &SessionMeta) -> Ordering {
    right
        .sort_timestamp_ms()
        .cmp(&left.sort_timestamp_ms())
        .then_with(|| right.created_at_ms.cmp(&left.created_at_ms))
        .then_with(|| right.id.cmp(&left.id))
}

pub(crate) async fn load_sessions<H: Host>(host: &H) -> Vec<SessionMeta> {
    let mut sessions = host.call_list_sessions().await.unwrap_or_default();
    sessions.sort_by(compare_sessions_newest_first);
    sessions
}

async fn load_running_kv<H: Host>(host: &H) -> Option<BTreeSet<String>> {
    let list_req = KvListReq {
        namespace: "loop_status".to_owned(),
        prefix: String::new(),
    };
    let res = call_json::<_, _, KvListRes>(host, services::STORAGE, "kv_list", &list_req)
        .await
        .ok()?;
    Some(
        res.entries
            .into_iter()
            .filter(|entry| entry.value.get("running").and_then(Value::as_bool) == Some(true))
            .map(|entry| entry.key)
            .collect(),
    )
}

async fn load_running_sessions_fallback<H: Host>(
    host: &H,
    sessions: &[SessionMeta],
) -> BTreeSet<String> {
    let mut running = BTreeSet::new();
    for session in sessions.iter().take(64) {
        if runtime::turn_running(host, &session.id).await {
            running.insert(session.id.clone());
        }
    }
    running
}

fn top_bar() -> UiNode {
    let brand = nodes::row(
        8,
        vec![
            UiNode::WindowControls,
            UiNode::Avatar {
                asset: "nacho-logo".to_owned(),
                size: Some(26),
                rounded: Some(6),
            },
            nodes::label("Nacho", TextSize::Sm, UiTone::Default, true),
        ],
    );
    let toggle = Action::new("rail-toggle", "service.ui.shell", "toggle_sidebar")
        .icon("panel-left")
        .tooltip("Collapse sidebar")
        .variant(ButtonVariant::Icon)
        .build();
    let mut style = nodes::bar_style(46);
    style.padding_x = Some(12);
    style.window_region = WindowRegion::Drag;
    nodes::boxed(style, vec![brand, toggle])
}

fn index_sessions(sessions: &[SessionMeta]) -> HashMap<&str, &SessionMeta> {
    sessions
        .iter()
        .map(|item| (item.id.as_str(), item))
        .collect()
}

fn root_ancestor<'a>(session_id: &'a str, by_id: &HashMap<&'a str, &'a SessionMeta>) -> &'a str {
    let mut current = session_id;
    for _ in 0..8 {
        let Some(meta) = by_id.get(current) else {
            break;
        };
        if !meta.is_subagent() {
            return &meta.id;
        }
        let Some(parent) = meta.parent_session_id.as_deref() else {
            break;
        };
        current = parent;
    }
    current
}

fn count_running_subagents(
    sessions: &[SessionMeta],
    by_id: &HashMap<&str, &SessionMeta>,
    running_ids: &BTreeSet<String>,
) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    for session in sessions {
        if !session.is_subagent() || !running_ids.contains(&session.id) {
            continue;
        }
        let target = root_ancestor(&session.id, by_id);
        if target != session.id {
            *counts.entry(target.to_owned()).or_insert(0) += 1;
        }
    }
    counts
}

fn expand_running_to_roots(
    by_id: &HashMap<&str, &SessionMeta>,
    running_ids: &BTreeSet<String>,
) -> BTreeSet<String> {
    let mut active = running_ids.clone();
    for id in running_ids {
        let root = root_ancestor(id, by_id);
        active.insert(root.to_owned());
    }
    active
}

impl ThreadListInput<'_> {
    fn query(&self) -> String {
        if self.sidebar_ui.search_open {
            String::new()
        } else {
            self.studio.search_query.trim().to_lowercase()
        }
    }
}

fn threads(input: &ThreadListInput<'_>, meta: &ThreadMeta<'_>) -> UiNode {
    let children = pins::cards(meta, input);
    UiNode::Scroll {
        id: "sidebar-threads".to_owned(),
        style: thread_scroll_style(),
        mode: nacho_contracts::ui::ScrollMode::Standard,
        on_near_start: None,
        on_near_end: None,
        children,
    }
}

fn thread_scroll_style() -> NodeStyle {
    NodeStyle {
        key: Some("sidebar-threads".into()),
        action_preview: Some(Box::new(nacho_contracts::ui::ActionPreview::Reorder {
            earlier: None,
            later: None,
        })),
        axis: Axis::Vertical,
        flex_grow: Some(1),
        padding_x: Some(8),
        padding_y: Some(4),
        gap: Some(4),
        ..NodeStyle::default()
    }
}

fn build_thread_meta<'a>(
    input: &'a ThreadListInput<'a>,
    by_id: &HashMap<&'a str, &'a SessionMeta>,
    child_counts: &'a BTreeMap<String, usize>,
    effective_running: &'a BTreeSet<String>,
) -> ThreadMeta<'a> {
    let active_root = input
        .studio
        .selected_session_id
        .as_deref()
        .map(|id| root_ancestor(id, by_id));
    ThreadMeta {
        show_zones: input.zones.len() > 1,
        studio: input.studio,
        now: input.now,
        runtimes: input.runtimes,
        projects: input.projects,
        icons: input.icons,
        child_counts,
        running_ids: effective_running,
        activity: input.activity,
        can_regenerate_title: input.can_regenerate_title,
        active_root_id: active_root,
    }
}

fn archived_threads<'a>(input: &ThreadListInput<'a>, query: &str) -> Vec<&'a SessionMeta> {
    input
        .sessions
        .iter()
        .filter(|session| {
            !session.is_subagent()
                && session.archived
                && matches_thread(session, input.projects.project_name_for(&session.id), query)
        })
        .collect()
}

fn archived_dock(input: &ThreadListInput<'_>, meta: &ThreadMeta<'_>) -> Option<UiNode> {
    let archived = archived_threads(input, &input.query());
    if archived.is_empty() {
        return None;
    }
    let open = input.sidebar_ui.archived_open;
    let mut bar = vec![archived_toggle_bar(archived.len(), open)];
    if let Some(undo) = &input.sidebar_ui.undo
        && undo.expires_at_ms > input.now
        && archived.iter().any(|s| s.id == undo.session_id)
    {
        bar.push(archive_undo(
            undo,
            input.sidebar_ui.archive_revision,
            input.now,
        ));
    }
    let toggle = nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            height: Some(44),
            align: Some(Align::Center),
            padding_x: Some(8),
            gap: Some(8),
            ..Default::default()
        },
        bar,
    );
    let mut rows = vec![toggle];
    if open {
        rows.push(archived_thread_list(meta, archived));
    }
    Some(archive_section(open, rows))
}

fn archive_section(open: bool, children: Vec<UiNode>) -> UiNode {
    nodes::boxed(
        NodeStyle {
            key: Some("sidebar-archive-section".into()),
            action_preview: Some(Box::new(nacho_contracts::ui::ActionPreview::Disclosure {
                on: ActionMatch {
                    service: SERVICE.into(),
                    action_id: "toggle_archived".into(),
                },
                expanded: open,
            })),
            ..Default::default()
        },
        children,
    )
}

fn archive_undo(undo: &state::ArchiveUndo, revision: u64, now: u64) -> UiNode {
    let leaving = undo.expires_at_ms.saturating_sub(now) <= u64::from(state::UNDO_MOTION_MS);
    let button = Action::new("undo-archive", SERVICE, "undo_archive")
        .icon("undo-2")
        .variant(ButtonVariant::Icon)
        .tooltip("Undo archive")
        .payload(json!({"session_id":undo.session_id,"revision":revision}))
        .build();
    nodes::boxed(
        NodeStyle {
            key: Some(format!("archive-undo-{revision}-{leaving}")),
            animation: Some(AnimationSpec {
                kind: if leaving {
                    AnimationKind::CollapseOut
                } else {
                    AnimationKind::SlideRight
                },
                duration_ms: state::UNDO_MOTION_MS,
                easing: AnimationEasing::EaseOut,
                repeat: false,
                live: false,
            }),
            exit: Some(Box::new(ExitMotion {
                kind: ExitKind::SlideLeft,
                duration_ms: state::UNDO_MOTION_MS,
                collapse: false,
                on: vec![ActionMatch {
                    service: SERVICE.to_owned(),
                    action_id: "undo_archive".to_owned(),
                }],
            })),
            ..Default::default()
        },
        vec![button],
    )
}

fn archived_toggle_bar(count: usize, open: bool) -> UiNode {
    let chevron = if open {
        "chevron-down"
    } else {
        "chevron-right"
    };
    let right = nodes::boxed(
        NodeStyle {
            key: Some("sidebar-archived-count".into()),
            layout_transition: Some(Box::new(LayoutTransition {
                duration_ms: state::UNDO_MOTION_MS,
                on_action: None,
            })),
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            gap: Some(6),
            ..Default::default()
        },
        vec![
            nodes::label(count.to_string(), TextSize::Xs, UiTone::Muted, false),
            nodes::icon(chevron, 13, UiTone::Muted),
        ],
    );
    UiNode::Clickable {
        id: "sidebar-archived-toggle".to_owned(),
        style: NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            justify: Some(Justify::Between),
            padding_x: Some(6),
            padding_y: Some(8),
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        active: false,
        service: SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "toggle_archived".to_owned(),
        payload: json!({}),
        children: vec![
            nodes::label("Archived", TextSize::Sm, UiTone::Muted, false),
            right,
        ],
        context_menu: Vec::new(),
    }
}

fn archived_thread_list(meta: &ThreadMeta<'_>, archived: Vec<&SessionMeta>) -> UiNode {
    let height = match archived.len() {
        1 => 80,
        2 => 140,
        _ => 172,
    };
    let items: Vec<UiNode> = archived
        .into_iter()
        .map(|session| thread_card(meta, session, false))
        .collect();
    UiNode::Scroll {
        id: "sidebar-archived-list".to_owned(),
        style: NodeStyle {
            axis: Axis::Vertical,
            height: Some(height),
            padding_x: Some(8),
            padding_y: Some(4),
            gap: Some(4),
            animation: Some(AnimationSpec {
                kind: AnimationKind::SlideDown,
                duration_ms: 160,
                easing: AnimationEasing::EaseOut,
                repeat: false,
                live: false,
            }),
            ..NodeStyle::default()
        },
        mode: nacho_contracts::ui::ScrollMode::Standard,
        on_near_start: None,
        on_near_end: None,
        children: items,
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

pub(crate) fn matches_thread(
    session: &SessionMeta,
    project_name: Option<&str>,
    query: &str,
) -> bool {
    query.is_empty()
        || session.title.to_lowercase().contains(query)
        || session.id.to_lowercase().contains(query)
        || project_name.is_some_and(|name| name.to_lowercase().contains(query))
}

fn selected_thread(meta: &ThreadMeta<'_>, session: &SessionMeta) -> bool {
    meta.studio.active_view == "chat"
        && (meta.studio.selected_session_id.as_deref() == Some(session.id.as_str())
            || meta.active_root_id == Some(session.id.as_str()))
}

fn thread_exit() -> Box<ExitMotion> {
    Box::new(ExitMotion {
        kind: ExitKind::SlideUp,
        collapse: true,
        duration_ms: 140,
        on: ["archive_session", "unarchive_session", "delete_session"]
            .into_iter()
            .map(|action_id| ActionMatch {
                service: SERVICE.into(),
                action_id: action_id.into(),
            })
            .collect(),
    })
}

fn thread_card(meta: &ThreadMeta<'_>, session: &SessionMeta, pinned: bool) -> UiNode {
    let selected = selected_thread(meta, session);
    let group_id = format!("thread-row-{}", session.id);
    let top_row = thread_card_top(session, &group_id, selected, pinned, meta);
    let bottom_row = thread_card_bottom(meta, session);
    let section = if session.archived {
        "archived"
    } else {
        "active"
    };
    let style = NodeStyle {
        key: Some(format!("sidebar-{section}-{}", session.id)),
        exit: Some(thread_exit()),
        layout_transition: Some(Box::new(LayoutTransition {
            duration_ms: 210,
            on_action: None,
        })),
        hover_group: Some(group_id),
        ..Default::default()
    };
    nodes::boxed(
        style,
        vec![UiNode::Clickable {
            id: format!("thread-{}", session.id),
            style: NodeStyle {
                axis: Axis::Vertical,
                padding_x: Some(10),
                padding_y: Some(6),
                gap: Some(2),
                bg: selected.then_some(SurfaceBg::Card),
                radius: Some(9),
                ..pins::drag_style(session, pinned)
            },
            active: selected,
            service: "service.ui.shell".to_owned(),
            plugin_id: ID.to_owned(),
            action_id: "select_session".to_owned(),
            payload: json!({ "session_id": &session.id }),
            children: vec![top_row, bottom_row],
            context_menu: thread_context_menu(session, meta.can_regenerate_title, pinned, false),
        }],
    )
}

fn title_presentation<'a>(
    session: &'a SessionMeta,
    activity: Option<&'a TitleActivity>,
    tint: UiTone,
) -> (&'a str, Option<Box<TextMotion>>) {
    let Some(entry) = activity else {
        return (&session.title, None);
    };
    let candidate = session.title_source == TitleSource::Auto
        && entry.candidate_title.as_ref() == Some(&session.title);
    let (text, effect, duration_ms, delay_ms) = match entry.phase {
        TitlePhase::Generating if session.title == entry.original_title || candidate => {
            (&entry.original_title, TextMotionKind::TintPulse, 1800, 120)
        }
        TitlePhase::Applied if candidate && session.title != entry.original_title => {
            (&session.title, TextMotionKind::TintRise, 320, 0)
        }
        _ => return (&session.title, None),
    };
    (
        text,
        Some(Box::new(TextMotion {
            token: entry.token.clone(),
            effect,
            duration_ms,
            delay_ms,
            tint,
        })),
    )
}

fn thread_card_top(
    session: &SessionMeta,
    group_id: &str,
    selected: bool,
    pinned: bool,
    meta: &ThreadMeta<'_>,
) -> UiNode {
    let activity = meta.activity.sessions.get(&session.id);
    let (label, text_motion) = title_presentation(session, activity, UiTone::Accent);
    let title = nodes::truncated_label(
        truncate_label(label, 26),
        TextSize::Sm,
        UiTone::Default,
        selected,
    );
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            justify: Some(Justify::Between),
            gap: Some(6),
            ..NodeStyle::default()
        },
        vec![
            if meta.show_zones && session.zone_id != "root" {
                nodes::row(
                    4,
                    vec![
                        navigation::thread_heading(&session.id, title, text_motion),
                        nodes::label(&session.zone_id, TextSize::Xs, UiTone::Muted, false),
                    ],
                )
            } else {
                navigation::thread_heading(&session.id, title, text_motion)
            },
            thread_actions(session, group_id, pinned),
        ],
    )
}

fn thread_context_menu(
    session: &SessionMeta,
    can_regenerate_title: bool,
    pinned: bool,
    compact: bool,
) -> Vec<DropdownItem> {
    let mut items = Vec::new();
    if !session.archived {
        items.push(pins::menu_item(session, pinned));
    }
    items.push(menu_action_item(ThreadMenuSpec {
        id: format!("ctx-rename-{}", session.id),
        label: "Rename thread",
        icon: "pencil",
        tone: UiTone::Default,
        action_id: "rename_thread",
        session_id: &session.id,
        divider: MenuDivider::None,
    }));
    if can_regenerate_title {
        items.push(menu_action_item(ThreadMenuSpec {
            id: format!("ctx-regenerate-title-{}", session.id),
            label: "Regenerate title",
            icon: "refresh-cw",
            tone: UiTone::Default,
            action_id: "regenerate_title",
            session_id: &session.id,
            divider: MenuDivider::None,
        }));
    }
    place_copy_action(&mut items, session, compact);
    if session.archived {
        items.push(menu_action_item(ThreadMenuSpec {
            id: format!("ctx-restore-thread-{}", session.id),
            label: "Restore thread",
            icon: "rotate-ccw",
            tone: UiTone::Default,
            action_id: "unarchive_session",
            session_id: &session.id,
            divider: MenuDivider::Before,
        }));
        items.push(menu_action_item(ThreadMenuSpec {
            id: format!("ctx-del-thread-{}", session.id),
            label: "Delete permanently",
            icon: "trash",
            tone: UiTone::Danger,
            action_id: "delete_session",
            session_id: &session.id,
            divider: MenuDivider::None,
        }));
    } else {
        items.push(menu_action_item(ThreadMenuSpec {
            id: format!("ctx-archive-thread-{}", session.id),
            label: "Archive thread",
            icon: "archive",
            tone: UiTone::Default,
            action_id: "archive_session",
            session_id: &session.id,
            divider: MenuDivider::Before,
        }));
    }
    items
}

fn place_copy_action(items: &mut Vec<DropdownItem>, session: &SessionMeta, compact: bool) {
    let mut copy = copy_id(session);
    if compact {
        copy.subtitle = None;
        items.push(copy);
    } else {
        items.insert(0, copy);
    }
}

struct ThreadMenuSpec<'a> {
    id: String,
    label: &'a str,
    icon: &'a str,
    tone: UiTone,
    action_id: &'a str,
    session_id: &'a str,
    divider: MenuDivider,
}

fn menu_action_item(spec: ThreadMenuSpec<'_>) -> DropdownItem {
    DropdownItem {
        id: spec.id,
        label: spec.label.to_owned(),
        subtitle: None,
        icon: Some(spec.icon.to_owned()),
        badge: None,
        group: None,
        group_icon: None,
        subgroup: None,
        subgroup_icon: None,
        detail: None,
        divider: spec.divider,
        active: false,
        disabled: false,
        tone: spec.tone,
        service: SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: spec.action_id.to_owned(),
        payload: json!({ "session_id": spec.session_id }),
        pin: None,
    }
}

fn child_badge(title: &str) -> (&'static str, &'static str) {
    if title.starts_with('@') {
        ("users", "Swarm")
    } else if title.starts_with('[') {
        ("bot", "Subagent")
    } else {
        ("git-branch", "Fork")
    }
}

fn thread_actions(session: &SessionMeta, group_id: &str, pinned: bool) -> UiNode {
    let mut buttons = Vec::new();
    if !session.archived {
        let (action, label) = pins::action(pinned);
        buttons.push(
            Action::new(&format!("thread-pin-{}", session.id), SERVICE, action)
                .icon("pin")
                .tooltip(label)
                .variant(ButtonVariant::CompactIcon)
                .payload(json!({ "session_id": &session.id }))
                .build(),
        );
    }
    let (id, action_id, icon, tooltip) = if session.archived {
        (
            format!("thread-restore-{}", session.id),
            "unarchive_session",
            "rotate-ccw",
            "Restore thread",
        )
    } else {
        (
            format!("thread-archive-{}", session.id),
            "archive_session",
            "archive",
            "Archive thread",
        )
    };
    buttons.push(
        Action::new(&id, SERVICE, action_id)
            .icon(icon)
            .tooltip(tooltip)
            .variant(ButtonVariant::CompactIcon)
            .payload(json!({ "session_id": &session.id }))
            .build(),
    );
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            width: Some(if session.archived { 22 } else { 44 }),
            height: Some(22),
            align: Some(Align::Center),
            justify: Some(Justify::Center),
            reveal_on_hover_group: Some(group_id.to_owned()),
            overflow: Some(OverflowMode::Visible),
            ..NodeStyle::default()
        },
        buttons,
    )
}

fn thread_meta_left(meta: &ThreadMeta<'_>, session: &SessionMeta) -> UiNode {
    let target = meta.runtimes.target_for(&session.id);
    let workspace = meta.projects.project_name_for(&session.id);
    let elapsed =
        search::age(meta.now, session).filter(|_| !meta.running_ids.contains(&session.id));
    let summary = match (workspace, elapsed) {
        (name, Some(time)) => format!(
            "{} · {time}",
            truncate_label(name.unwrap_or(&target.label), 13)
        ),
        (Some(name), None) => format!(
            "{} · {}",
            truncate_label(name, 12),
            truncate_label(&target.label, 12)
        ),
        (None, None) => truncate_label(&target.label, 16),
    };
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            gap: Some(5),
            flex_grow: Some(1),
            overflow: Some(OverflowMode::Hidden),
            ..NodeStyle::default()
        },
        vec![
            nodes::icon(runtime::icon(&target), 12, UiTone::Muted),
            nodes::truncated_label(summary, TextSize::Xs, UiTone::Muted, false),
        ],
    )
}

fn thread_card_bottom(meta: &ThreadMeta<'_>, session: &SessionMeta) -> UiNode {
    let left = thread_meta_left(meta, session);
    let mut right_items = Vec::new();
    if meta.running_ids.contains(&session.id) {
        right_items.push(UiNode::Spinner {
            label: Some("Working".into()),
            size: Some(12),
        });
    } else if session.parent_session_id.is_some() {
        let (icon, label) = child_badge(&session.title);
        right_items.push(nodes::icon(icon, 11, UiTone::Muted));
        right_items.push(nodes::truncated_label(
            label,
            TextSize::Xs,
            UiTone::Muted,
            false,
        ));
    }
    let child_count = meta.child_counts.get(&session.id).copied().unwrap_or(0);
    if child_count > 0 {
        right_items.push(nodes::icon("bot", 12, UiTone::Warning));
        right_items.push(nodes::truncated_label(
            format!("+{child_count}"),
            TextSize::Xs,
            UiTone::Warning,
            true,
        ));
    }
    if let Some(icon) = meta.icons.for_thread(&session.id) {
        right_items.push(nodes::icon(icon, 15, UiTone::Default));
    }
    let mut children = vec![left];
    if !right_items.is_empty() {
        children.push(nodes::boxed(
            NodeStyle {
                axis: Axis::Horizontal,
                align: Some(Align::Center),
                gap: Some(5),
                ..NodeStyle::default()
            },
            right_items,
        ));
    }
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            height: Some(18),
            align: Some(Align::Center),
            justify: Some(Justify::Between),
            gap: Some(6),
            overflow: Some(OverflowMode::Hidden),
            ..NodeStyle::default()
        },
        children,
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

fn copy_id(session: &SessionMeta) -> DropdownItem {
    DropdownItem {
        id: format!("ctx-copy-id-{}", session.id),
        label: "Copy thread ID".to_owned(),
        subtitle: Some(session.id.clone()),
        icon: Some("copy".to_owned()),
        badge: None,
        group: None,
        group_icon: None,
        subgroup: None,
        subgroup_icon: None,
        detail: None,
        divider: MenuDivider::None,
        active: false,
        disabled: false,
        tone: UiTone::Default,
        service: "client.clipboard".to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "copy".to_owned(),
        payload: json!({ "text": &session.id }),
        pin: None,
    }
}

async fn load_zones(host: &impl Host) -> Vec<nacho_contracts::permissions::ZoneGrants> {
    let result: Result<nacho_contracts::permissions::ListZonesRes, _> =
        call_json(host, services::PERMISSIONS, "list_zones", &Value::Null).await;
    result.map_or_else(|_| Vec::new(), |list| list.zones)
}

fn apply_zone_filter(
    zones: &[nacho_contracts::permissions::ZoneGrants],
    ui: &SidebarUiState,
    sessions: &mut Vec<SessionMeta>,
) {
    if zones.len() > 1
        && let Some(id) = ui.zone_filter.as_ref()
        && zones.iter().any(|z| z.zone_id == *id)
    {
        sessions.retain(|s| s.zone_id == *id);
    }
}

async fn filter_zones(
    host: &impl Host,
    ui: &SidebarUiState,
    sessions: &mut Vec<SessionMeta>,
) -> Vec<nacho_contracts::permissions::ZoneGrants> {
    let zones = load_zones(host).await;
    apply_zone_filter(&zones, ui, sessions);
    zones
}

fn zone_filter(input: &ThreadListInput<'_>) -> Option<UiNode> {
    if input.zones.len() < 2 {
        return None;
    }
    let chip = |id: &str, label: &str| {
        Action::new(&format!("zone-{id}"), SERVICE, "set_zone_filter")
            .label(label)
            .variant(
                if input.sidebar_ui.zone_filter.as_deref().unwrap_or_default() == id {
                    ButtonVariant::Secondary
                } else {
                    ButtonVariant::Ghost
                },
            )
            .payload(json!({"zone_id":id}))
            .build()
    };
    let mut chips = vec![chip("", "All")];
    chips.extend(input.zones.iter().map(|z| chip(&z.zone_id, &z.label)));
    Some(nodes::row(4, chips))
}

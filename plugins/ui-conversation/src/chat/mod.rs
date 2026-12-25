mod compact;
mod composer;
mod history;
mod images;
mod suggest;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard};

use nacho_contracts::agent::{
    FollowUpItem, FollowUpListReq, FollowUpListRes, FollowUpMode,
};
use nacho_contracts::exec::ExecStreams;
use nacho_contracts::orchestration::{ListTaskViewsReq, ListTaskViewsRes, TaskView};
use nacho_contracts::projects::{GitStatusRes, ProjectInfo};
use nacho_contracts::runtime::{RuntimeReadiness, RuntimeTarget};
use nacho_contracts::services;
use nacho_contracts::session::{
    GetSessionReq, GetSessionRes, ListSessionsRes, SessionEvent, SessionMeta, TitleActivity,
    TitleActivityRes, TitlePhase, TitleSource,
};
use nacho_contracts::storage::{KvGetReq, KvGetRes};
use nacho_contracts::tools::{TurnStatusReq, TurnStatusRes};
use nacho_contracts::ui::{
    Align, Axis, ButtonVariant, DropdownItem, Justify, LayoutTransition, MenuDivider,
    MenuPlacement, NodeStyle, SuggestGroup, SurfaceBg, TextMotion, TextMotionKind, TextSize,
    UiActionReq, UiClientContext, UiClientRequest, UiFormFactor, UiMediaRule, UiNode, UiTone,
};
use nacho_contracts::workspace::{SnapshotReq, SnapshotRes};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::cache::{CachedChatFrame, LiveDraftState, LivePhase};
use crate::events;
use crate::events::subagents;
use crate::host::{Host, HostError, call_json, join2};
use crate::manifest::{ID, SERVICE};
use crate::nodes::{self, Action, Dropdown};
use crate::pending::{self, PendingUser};
use crate::projects::{self, ProjectsView};
use crate::providers;
use crate::runtime;
use crate::state::{self, StudioState};

use self::composer::{ComposerData, composer_surface, hero};

pub(crate) const SETUP_MESSAGE: &str = "Draft kept. Connect a model, then return to send.";

const MAX_CACHED_SESSIONS: usize = 4;

struct CachedEventUi {
    session_id: String,
    earliest_seq: u64,
    fingerprint: (usize, u64),
    tail_fp: Option<(usize, u64)>,
    providers_fp: u64,
    subagents_fp: u64,
    has_events: bool,
    latest_context: Option<(u64, Option<u64>)>,
    files: BTreeMap<String, usize>,
    history: events::History,
    running: bool,
    events: Arc<images::EventBuffer>,
}

struct EventsRenderInputs<'a> {
    cache: &'a EventsCache,
    running: bool,
    files: &'a BTreeMap<String, usize>,
    providers: &'a providers::ProvidersView,
    tasks: &'a [TaskView],
    expanded: &'a BTreeSet<String>,
    now_ms: u64,
    subagents_fp: u64,
}

struct CacheChunk {
    session_id: String,
    earliest_seq: u64,
    fingerprint: (usize, u64),
    tail_fp: Option<(usize, u64)>,
    has_events: bool,
    latest_context: Option<(u64, Option<u64>)>,
    events: Arc<images::EventBuffer>,
}

fn build_and_store(
    chunk: CacheChunk,
    input: &EventsRenderInputs<'_>,
    providers_fp: u64,
) -> events::History {
    let built = events::build_history(
        &chunk.events,
        input.files,
        input.providers,
        events::SubagentsInput {
            tasks: input.tasks,
            expanded: input.expanded,
            now_ms: input.now_ms,
        },
        input.running,
    );
    store_events_cache(input.cache, CachedEventUi {
        session_id: chunk.session_id,
        earliest_seq: chunk.earliest_seq,
        fingerprint: chunk.fingerprint,
        tail_fp: chunk.tail_fp,
        providers_fp,
        subagents_fp: input.subagents_fp,
        has_events: chunk.has_events,
        latest_context: chunk.latest_context,
        files: input.files.clone(),
        history: built.clone(),
        running: input.running,
        events: chunk.events,
    });
    built
}

enum LoadedEvents {
    Empty,
    Cached {
        session_id: String,
        earliest_seq: u64,
        fingerprint: (usize, u64),
        tail_fp: Option<(usize, u64)>,
        providers_fp: u64,
        subagents_fp: u64,
        has_events: bool,
        latest_context: Option<(u64, Option<u64>)>,
        files: BTreeMap<String, usize>,
        history: events::History,
        running: bool,
        events: Arc<images::EventBuffer>,
    },
    Fresh {
        session_id: String,
        earliest_seq: u64,
        fingerprint: (usize, u64),
        tail_fp: Option<(usize, u64)>,
        events: Arc<images::EventBuffer>,
    },
}

impl LoadedEvents {
    fn earliest_older_seq(&self) -> Option<u64> {
        match self {
            Self::Empty => None,
            Self::Cached { earliest_seq, .. } | Self::Fresh { earliest_seq, .. } => {
                (*earliest_seq > 1).then_some(*earliest_seq)
            }
        }
    }

    fn has_user_after(&self, seq: u64) -> bool {
        let recorded = |event: &SessionEvent| {
            event.seq > seq && event.kind == "user_message" && !events::is_internal_wakeup(event)
        };
        match self {
            Self::Empty => false,
            Self::Cached { events, .. } | Self::Fresh { events, .. } => events.iter().any(recorded),
        }
    }

    fn has_events(&self) -> bool {
        match self {
            Self::Empty => false,
            Self::Cached { has_events, .. } => *has_events,
            Self::Fresh { events, .. } => !events.is_empty(),
        }
    }

    fn latest_context(&self) -> Option<(u64, Option<u64>)> {
        match self {
            Self::Empty => None,
            Self::Cached { latest_context, .. } => *latest_context,
            Self::Fresh { events, .. } => events::latest_context_snapshot(events),
        }
    }

    #[cfg_attr(not(all(target_arch = "wasm32", target_os = "wasi")), allow(dead_code))]
    fn fingerprint(&self) -> (usize, u64) {
        match self {
            Self::Empty => (0, 0),
            Self::Cached {
                fingerprint,
                tail_fp,
                ..
            }
            | Self::Fresh {
                fingerprint,
                tail_fp,
                ..
            } => tail_fp.unwrap_or(*fingerprint),
        }
    }

    fn into_history(self, input: &EventsRenderInputs<'_>) -> events::History {
        let pfp = providers_fingerprint(input.providers);
        let chunk = match self {
            Self::Empty => return events::History::default(),
            Self::Cached {
                session_id,
                earliest_seq,
                fingerprint,
                tail_fp,
                providers_fp,
                subagents_fp,
                has_events,
                latest_context,
                files: cached_files,
                history,
                running,
                events,
            } => {
                if running == input.running
                    && &cached_files == input.files
                    && providers_fp == pfp
                    && subagents_fp == input.subagents_fp
                {
                    return history;
                }
                CacheChunk {
                    session_id,
                    earliest_seq,
                    fingerprint,
                    tail_fp,
                    has_events,
                    latest_context,
                    events,
                }
            }
            Self::Fresh {
                session_id,
                earliest_seq,
                fingerprint,
                tail_fp,
                events,
            } => CacheChunk {
                session_id,
                earliest_seq,
                fingerprint,
                tail_fp,
                has_events: !events.is_empty(),
                latest_context: events::latest_context_snapshot(&events),
                events,
            },
        };
        build_and_store(chunk, input, pfp)
    }
}

fn providers_fingerprint(view: &providers::ProvidersView) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut mix = |bytes: &[u8]| {
        for &b in bytes {
            hash ^= u64::from(b);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
    };
    if let Some(engine) = &view.engine {
        mix(engine.icon.as_bytes());
    }
    for p in &view.state.providers {
        mix(p.id.as_bytes());
        mix(p.protocol.as_bytes());
        if let Some(icon) = &p.icon {
            mix(icon.as_bytes());
        }
        for (k, v) in &p.model_labels {
            mix(k.as_bytes());
            mix(v.as_bytes());
        }
    }
    hash
}

#[cfg(test)]
pub(crate) static RENDER_LOCK: Mutex<()> = Mutex::new(());

#[derive(Default)]
pub(crate) struct EventsCache(Mutex<Vec<CachedEventUi>>);

impl EventsCache {
    fn entries(&self) -> MutexGuard<'_, Vec<CachedEventUi>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn store_events_cache(cache: &EventsCache, entry: CachedEventUi) {
    let mut guard = cache.entries();
    guard.retain(|existing| existing.session_id != entry.session_id);
    guard.push(entry);
    if guard.len() > MAX_CACHED_SESSIONS {
        let excess = guard.len() - MAX_CACHED_SESSIONS;
        guard.drain(..excess);
    }
}

fn replace_cached_events(
    cache: &EventsCache,
    session_id: &str,
    earliest_seq: u64,
    fingerprint: (usize, u64),
    events: Arc<images::EventBuffer>,
) {
    let mut guard = cache.entries();
    if let Some(entry) = guard.iter_mut().find(|e| e.session_id == session_id) {
        entry.earliest_seq = earliest_seq;
        entry.fingerprint = fingerprint;
        entry.has_events = !events.is_empty();
        entry.latest_context = events::latest_context_snapshot(&events);
        entry.providers_fp = 0;
        entry.events = events;
    }
}

pub(crate) async fn load_older_history<H: Host>(
    host: &H,
    session_id: &str,
    before_seq: u64,
) -> Option<u64> {
    history::load_older(host, session_id, before_seq).await
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

#[derive(Debug, Default, Deserialize)]
struct RenderSlotRes {
    #[serde(default)]
    nodes: Vec<UiNode>,
}

pub(crate) async fn shell_slot<H: Host>(
    host: &H,
    slot: &str,
    client_context: Option<&UiClientContext>,
) -> Vec<UiNode> {
    let request = UiClientRequest {
        request: json!({ "slot": slot }),
        client_context: client_context.cloned(),
    };
    call_json::<_, _, RenderSlotRes>(host, "service.ui.shell", "render_slot", &request)
        .await
        .map_or_else(|_| Vec::new(), |res| res.nodes)
}

fn is_drawer_open(drawer: &str) -> bool {
    !drawer.is_empty() && drawer != "closed"
}

fn format_context_usage(tokens: u64, window: Option<u64>) -> String {
    if tokens == 0 {
        return "0% context".into();
    }
    match window.filter(|&v| v > 0) {
        Some(limit) => {
            let pct = tokens.saturating_mul(100) / limit;
            if pct == 0 {
                "<1% context".into()
            } else {
                format!("{pct}% context")
            }
        }
        None => format!("{tokens} context tokens"),
    }
}

fn resolve_context_label(loaded: &LoadedEvents, fallback: String) -> String {
    loaded
        .latest_context()
        .map_or(fallback, |(tokens, window)| format_context_usage(tokens, window))
}

async fn context_label<H: Host>(host: &H, sid: Option<&str>) -> String {
    let Some(id) = sid else { return "0% context".into() };
    let Ok(data) = host
        .call(services::SESSION, "get_checkpoint", json!({"session_id": id}))
        .await
    else {
        return "Enter to send".into();
    };
    let checkpoint = &data["checkpoint"];
    let Some(tokens) = checkpoint["prompt_usage"]["prompt_tokens"].as_u64() else {
        return "Enter to send".into();
    };
    format_context_usage(tokens, checkpoint["context_window"].as_u64())
}

struct StageInputs {
    context: String,
    sessions: Vec<SessionMeta>,
    activity: Option<TitleActivity>,
    runtimes: runtime::RuntimeView,
    providers: providers::ProvidersView,
    projects: ProjectsView,
    slash: Vec<SuggestGroup>,
    loaded_events: LoadedEvents,
    history_notice: Option<UiNode>,
    task_views: Vec<TaskView>,
    expanded_groups: BTreeSet<String>,
    pending: Option<PendingUser>,
    running: bool,
    turn_detail: Option<String>,
    cancel_action: Option<UiActionReq>,
    services: StageServices,
}

async fn stage_providers<H: Host>(host: &H, studio: &StudioState) -> providers::ProvidersView {
    match &studio.selected_session_id {
        Some(id) => providers::load_for_session(host, Some(id.clone())).await,
        None => providers::load(host).await,
    }
}

async fn load_projects_and_suggestions<H: Host>(
    host: &H,
    sid: Option<&str>,
) -> (ProjectsView, Vec<SuggestGroup>) {
    let (projects, commands) = join2(projects::load(host, sid), suggest::commands(host)).await;
    let files = match projects.active.as_ref() {
        Some(project) => suggest::workspace_files(host, sid, &project.id).await,
        None => Vec::new(),
    };
    (projects, suggest::build_groups(commands, files))
}

pub(crate) async fn load_task_views<H: Host>(
    host: &H,
    session_id: Option<&str>,
) -> Vec<TaskView> {
    let Some(session_id) = session_id else {
        return Vec::new();
    };
    let request = ListTaskViewsReq {
        root_session_id: None,
        parent_session_id: Some(session_id.to_owned()),
    };
    call_json::<_, _, ListTaskViewsRes>(host, services::ORCHESTRATION, "list_task_views", &request)
        .await
        .map_or_else(|_| Vec::new(), |response| response.tasks)
}

#[cfg_attr(all(target_arch = "wasm32", target_os = "wasi"), allow(dead_code))]
pub(crate) async fn subagents_fingerprint<H: Host>(
    host: &H,
    session_id: Option<&str>,
) -> u64 {
    let (tasks, expanded) = join2(
        load_task_views(host, session_id),
        subagents::load_expanded(host),
    )
    .await;
    subagents::cache_fingerprint(&tasks, &expanded, subagents::now_ms())
}

async fn load_stage_inputs<H: Host>(
    host: &H,
    studio: &StudioState,
    preloaded: Option<(Vec<TaskView>, BTreeSet<String>)>,
) -> StageInputs {
    let sid = studio.selected_session_id.as_deref();
    let pending = pending::load(host, sid).await;
    let (
        ((sessions, runtimes), (providers, (projects, slash))),
        ((loaded_events, history_notice), (services, context)),
    ) = join2(
        join2(
            join2(load_sessions(host, sid), runtime::view(host, sid)),
            join2(
                stage_providers(host, studio),
                load_projects_and_suggestions(host, sid),
            ),
        ),
        join2(
            history::load(host, sid),
            join2(stage_services(host), context_label(host, sid)),
        ),
    )
    .await;
    let status = if runtimes.active.enabled && runtimes.active.readiness == RuntimeReadiness::Ready
    {
        turn_status(host, sid).await
    } else {
        TurnStatus::default()
    };
    let context = resolve_context_label(&loaded_events, context);
    let (task_views, expanded_groups) = match preloaded {
        Some(pair) => pair,
        None => {
            join2(
                load_task_views(host, sid),
                subagents::load_expanded(host),
            )
            .await
        }
    };
    let pending = pending.filter(|draft| !loaded_events.has_user_after(draft.after_seq));
    StageInputs {
        context,
        sessions,
        activity: load_activity(host, sid).await,
        runtimes,
        providers,
        projects,
        slash,
        loaded_events,
        history_notice,
        task_views,
        expanded_groups,
        running: status.turn.running,
        cancel_action: status.cancel_action,
        turn_detail: pending
            .as_ref()
            .map(|_| "Starting...".to_owned())
            .or(status.turn.detail),
        pending,
        services,
    }
}

#[cfg_attr(not(all(target_arch = "wasm32", target_os = "wasi")), allow(dead_code))]
pub(crate) struct StageFrameInfo {
    pub events_fp: Option<(usize, u64)>,
    pub has_pending: bool,
    pub running: bool,
    pub subagents_fp: u64,
}

pub(crate) async fn stage_with_frame<H: Host>(
    host: &H,
    client_context: Option<&UiClientContext>,
) -> Result<(UiNode, CachedChatFrame), HostError> {
    let (node, frame, _) = stage_with_frame_info_preloaded(host, None, client_context).await?;
    Ok((node, frame))
}

pub(crate) async fn stage_with_frame_info_preloaded<H: Host>(
    host: &H,
    preloaded: Option<(Vec<TaskView>, BTreeSet<String>)>,
    client_context: Option<&UiClientContext>,
) -> Result<(UiNode, CachedChatFrame, StageFrameInfo), HostError> {
    let studio = state::load(host).await?;
    let inputs = load_stage_inputs(host, &studio, preloaded).await;
    let active_subagents = subagents::any_active(&inputs.task_views);
    subagents::sync_timer(host, active_subagents, studio.selected_session_id.as_deref()).await;
    let now_ms = subagents::now_ms();
    let info = StageFrameInfo {
        events_fp: inputs
            .history_notice
            .is_none()
            .then(|| inputs.loaded_events.fingerprint()),
        has_pending: inputs.pending.is_some(),
        running: inputs.running,
        subagents_fp: subagents::cache_fingerprint(
            &inputs.task_views,
            &inputs.expanded_groups,
            now_ms,
        ),
    };
    let has_messages = inputs.history_notice.is_some()
        || inputs.loaded_events.has_events()
        || inputs.pending.is_some()
        || inputs.running;
    let extras = load_stage_extras(host, &studio, &inputs, has_messages, client_context).await?;
    let live = LiveDraftState {
        phase: if inputs.running || inputs.pending.is_some() {
            LivePhase::Running
        } else {
            LivePhase::Idle
        },
        detail: inputs.turn_detail.clone(),
        markdown: extras.stream_draft,
        exec: extras.exec_draft.unwrap_or_default(),
    };
    let (node, frame) = finalize_chat_stage(host.events_cache(), StageBuildContext {
        compact: nodes::is_compact(client_context),
        form_factor: client_context.map(|client| client.form_factor).unwrap_or_default(),
        studio,
        inputs,
        live,
        has_messages,
        files: extras.files,
        git: extras.git,
        header_extra: extras.header_extra,
        composer_top: extras.composer_top,
        drawer_nodes: extras.drawer_nodes,
    });
    Ok((node, frame, info))
}

struct StageExtras {
    stream_draft: Option<String>,
    exec_draft: Option<ExecStreams>,
    files: BTreeMap<String, usize>,
    git: GitStatusRes,
    header_extra: Vec<UiNode>,
    composer_top: Vec<UiNode>,
    drawer_nodes: Vec<UiNode>,
}

async fn load_stage_extras<H: Host>(
    host: &H,
    studio: &StudioState,
    inputs: &StageInputs,
    has_messages: bool,
    client_context: Option<&UiClientContext>,
) -> Result<StageExtras, HostError> {
    let load_drawer = has_messages
        && studio.selected_session_id.is_some()
        && (nodes::is_compact(client_context)
            || (!studio.focused() && is_drawer_open(&studio.drawer)));
    let (((stream_draft, exec_draft), extras), ((header_extra, composer_top), drawer_nodes)) =
        join2(
            join2(
                load_live_drafts(host, studio, inputs.running),
                load_thread_extras(host, studio, &inputs.projects, has_messages),
            ),
            join2(
                join2(
                    shell_slot(host, "header_extra", client_context),
                    shell_slot(host, "composer_top", client_context),
                ),
                async {
                    if load_drawer {
                        shell_slot(host, "right_drawer", client_context).await
                    } else {
                        Vec::new()
                    }
                },
            ),
        )
        .await;
    let (files, git) = extras?;
    let mut composer_top = composer_top;
    if let Some(session_id) = studio.selected_session_id.as_deref() {
        let list = runtime::turn_call::<FollowUpListRes>(
            host,
            session_id,
            "followups_read",
            &FollowUpListReq {
                session_id: session_id.to_owned(),
            },
        )
        .await
        .unwrap_or_default();
        let sending = pending::followups::load(host, session_id, &list).await;
        if let Some(tray) = followup_tray(session_id, list, sending) {
            composer_top.push(tray);
        }
    }
    Ok(StageExtras {
        stream_draft,
        exec_draft,
        files,
        git,
        header_extra,
        composer_top,
        drawer_nodes,
    })
}

fn followup_tray(
    session_id: &str,
    mut list: FollowUpListRes,
    sending: Vec<pending::followups::Preview>,
) -> Option<UiNode> {
    if list.items.is_empty() && sending.is_empty() {
        return None;
    }
    let mut rows = Vec::new();
    list.items.retain(|item| {
        if item.mode != FollowUpMode::Steer {
            return true;
        }
        let preview =
            pending::followups::preview(&item.content, item.images.len() + item.audio.len() + item.attachments.len());
        rows.push(nodes::row(
            8,
            vec![
                nodes::bold("Steering…", TextSize::Xs, UiTone::Muted),
                nodes::text(preview, TextSize::Sm, UiTone::Default),
            ],
        ));
        false
    });
    if !list.items.is_empty() {
        rows.push(queued_followups(session_id, &list));
    }
    for preview in sending {
        let label = match preview.mode {
            FollowUpMode::Steer => "Steering…",
            FollowUpMode::Interrupt => "Interrupting…",
            FollowUpMode::Queue => "Queuing…",
            FollowUpMode::Hold => "Holding…",
        };
        rows.push(nodes::row(
            8,
            vec![
                nodes::bold(label, TextSize::Xs, UiTone::Muted),
                nodes::text(preview.text, TextSize::Sm, UiTone::Default),
            ],
        ));
    }
    Some(nodes::boxed(
        NodeStyle {
            key: Some("followup-tray".to_owned()),
            axis: Axis::Vertical,
            gap: Some(4),
            ..NodeStyle::default()
        },
        rows,
    ))
}

fn queued_followups(session_id: &str, list: &FollowUpListRes) -> UiNode {
    use nacho_contracts::ui::{ActionMatch, ActionPreview, ExitKind, ExitMotion};
    let action = |id: &str| ActionMatch {
        service: SERVICE.into(),
        action_id: id.into(),
    };
    let count = list.items.len();
    let header = nodes::boxed(
        NodeStyle {
            key: Some(format!("followup-header-{session_id}-{}", list.paused)),
            action_preview: Some(Box::new(ActionPreview::Replace {
                on: vec![action("followup_set_paused")],
                replacement: UiNode::Spinner {
                    label: Some(queue_label(!list.paused, count)),
                    size: Some(14),
                },
            })),
            ..Default::default()
        },
        vec![followup_tray_header(session_id, count, list.paused)],
    );
    let rows = list
        .items
        .iter()
        .enumerate()
        .map(|(i, item)| followup_row(session_id, item, i, count))
        .collect();
    let queue = nodes::boxed(
        NodeStyle {
            key: Some(format!("followup-order-{session_id}")),
            gap: Some(4),
            action_preview: Some(Box::new(ActionPreview::Reorder {
                earlier: Some(action("followup_move_up")),
                later: Some(action("followup_move_down")),
            })),
            ..Default::default()
        },
        rows,
    );
    nodes::boxed(
        NodeStyle {
            key: Some(format!("followup-queued-{session_id}")),
            gap: Some(4),
            exit: Some(Box::new(ExitMotion {
                kind: ExitKind::SlideUp,
                duration_ms: 140,
                collapse: true,
                on: vec![action("followup_clear")],
            })),
            ..Default::default()
        },
        vec![header, queue],
    )
}

fn queue_label(paused: bool, count: usize) -> String {
    if paused {
        format!("Paused · {count} queued")
    } else {
        format!("Up next · {count}")
    }
}

fn followup_tray_header(session_id: &str, count: usize, paused: bool) -> UiNode {
    let mut actions = Vec::new();
    if paused {
        actions.push(
            Action::new("followup-resume", SERVICE, "followup_set_paused")
                .label("Resume queue")
                .payload(json!({ "session_id": session_id, "paused": false }))
                .build(),
        );
    } else {
        actions.push(
            Action::new("followup-pause", SERVICE, "followup_set_paused")
                .icon("pause")
                .tooltip("Hold queued follow-ups after the current turn")
                .payload(json!({ "session_id": session_id, "paused": true }))
                .build(),
        );
    }
    actions.push(
        Action::new("followup-clear", SERVICE, "followup_clear")
            .icon("trash-2")
            .tooltip("Clear queued follow-ups")
            .payload(json!({ "session_id": session_id }))
            .build(),
    );
    let label = queue_label(paused, count);
    nodes::justify_row(
        8,
        Justify::Between,
        vec![
            nodes::bold(label, TextSize::Xs, UiTone::Muted),
            nodes::row(4, actions),
        ],
    )
}

fn followup_row(session_id: &str, item: &FollowUpItem, index: usize, len: usize) -> UiNode {
    let preview =
        pending::followups::preview(&item.content, item.images.len() + item.audio.len() + item.attachments.len());
    let controls = vec![
        Action::new(&format!("followup-up-{}", item.id), SERVICE, "followup_move_up")
            .icon("arrow-up")
            .tooltip("Move up")
            .disabled(index == 0)
            .payload(json!({ "session_id": session_id, "id": item.id }))
            .build(),
        Action::new(&format!("followup-down-{}", item.id), SERVICE, "followup_move_down")
            .icon("arrow-down")
            .tooltip("Move down")
            .disabled(index + 1 >= len)
            .payload(json!({ "session_id": session_id, "id": item.id }))
            .build(),
        followup_mode_dropdown(session_id, item),
        Action::new(&format!("followup-remove-{}", item.id), SERVICE, "followup_remove")
            .icon("x")
            .tooltip("Remove from queue")
            .payload(json!({ "session_id": session_id, "id": item.id }))
            .build(),
    ];
    nodes::boxed(
        NodeStyle {
            key: Some(format!("followup-row-{}", item.id)),
            layout_transition: Some(Box::new(LayoutTransition {
                duration_ms: 210,
                on_action: None,
            })),
            axis: Axis::Horizontal,
            gap: Some(8),
            exit: Some(Box::new(nacho_contracts::ui::ExitMotion {
                kind: nacho_contracts::ui::ExitKind::SlideUp,
                duration_ms: 140,
                collapse: true,
                on: vec![nacho_contracts::ui::ActionMatch {
                    service: SERVICE.into(),
                    action_id: "followup_remove".into(),
                }],
            })),
            ..Default::default()
        },
        vec![
            nodes::boxed(
                NodeStyle {
                    flex_grow: Some(1),
                    ..NodeStyle::default()
                },
                vec![nodes::text(preview, TextSize::Sm, UiTone::Default)],
            ),
            nodes::row(4, controls),
        ],
    )
}

fn followup_mode_dropdown(session_id: &str, item: &FollowUpItem) -> UiNode {
    let items = [
        (FollowUpMode::Queue, "queue", "Queue"),
        (FollowUpMode::Hold, "hold", "Hold"),
        (FollowUpMode::Steer, "steer", "Steer"),
        (
            FollowUpMode::Interrupt,
            "interrupt",
            "Interrupt and replace",
        ),
    ]
    .into_iter()
    .map(|(mode, id, label)| DropdownItem {
        id: format!("followup-mode-{}-{id}", item.id),
        label: label.to_owned(),
        subtitle: None,
        icon: None,
        badge: None,
        group: None,
        group_icon: None,
        subgroup: None,
        subgroup_icon: None,
        detail: None,
        divider: MenuDivider::None,
        active: item.mode == mode,
        disabled: false,
        tone: UiTone::Default,
        service: SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "followup_set_mode".to_owned(),
        payload: json!({ "session_id": session_id, "id": item.id, "mode": id }),
        pin: None,
    })
    .collect();
    let label = match item.mode {
        FollowUpMode::Queue => "Queue",
        FollowUpMode::Hold => "Hold",
        FollowUpMode::Steer => "Steer",
        FollowUpMode::Interrupt => "Interrupt",
    };
    Dropdown::new(&format!("followup-mode-{}", item.id), label)
        .placement(MenuPlacement::Top)
        .items(items)
        .build()
}

struct StageBuildContext {
    compact: bool,
    form_factor: UiFormFactor,
    studio: StudioState,
    inputs: StageInputs,
    live: LiveDraftState,
    has_messages: bool,
    files: BTreeMap<String, usize>,
    git: GitStatusRes,
    header_extra: Vec<UiNode>,
    composer_top: Vec<UiNode>,
    drawer_nodes: Vec<UiNode>,
}

fn stage_header(ctx: &StageBuildContext) -> (UiNode, Option<UiNode>) {
    let sid = ctx.studio.selected_session_id.as_deref();
    let fallback = if ctx.compact {
        "New thread"
    } else {
        "New Thread"
    };
    let (title, text_motion) = thread_title(sid, &ctx.inputs, fallback);
    let parent_link = subagent_parent(&ctx.studio, &ctx.inputs.sessions);
    let banner = ctx.studio.status_banner.as_deref().map(banner_row);
    let banner = match (&ctx.inputs.history_notice, banner) {
        (Some(notice), Some(other)) => Some(nodes::boxed(
            NodeStyle::default(),
            vec![other, notice.clone()],
        )),
        (notice, other) => other.or_else(|| notice.clone()),
    };
    if ctx.compact {
        let top = compact::header(ctx, &title, text_motion, parent_link.as_ref());
        return (top, banner);
    }
    let top = header(HeaderData {
        title: &title,
        text_motion,
        parent: parent_link.as_ref(),
        active: &ctx.inputs.runtimes.active,
        project: ctx.inputs.projects.active.as_ref(),
        git: &ctx.git,
        studio: &ctx.studio,
        has_messages: ctx.has_messages,
        header_extra: ctx.header_extra.clone(),
    });
    (top, banner)
}

fn finalize_chat_stage(cache: &EventsCache, ctx: StageBuildContext) -> (UiNode, CachedChatFrame) {
    let sid = ctx.studio.selected_session_id.as_deref();
    let now_ms = subagents::now_ms();
    let subagents_fp =
        subagents::cache_fingerprint(&ctx.inputs.task_views, &ctx.inputs.expanded_groups, now_ms);
    let attachment_scope = ctx
        .inputs
        .services
        .file_store
        .then(|| sid.unwrap_or("default"));
    let composer = ComposerData {
        context: &ctx.inputs.context,
        runtimes: &ctx.inputs.runtimes,
        providers: &ctx.inputs.providers,
        projects: (!ctx.has_messages).then_some(&ctx.inputs.projects),
        suggest: &ctx.inputs.slash,
        running: ctx.inputs.running,
        attachment_scope,
    };
    let (top, banner) = stage_header(&ctx);
    if !ctx.has_messages {
        let hero_node = hero(composer, &ctx.studio, ctx.composer_top, ctx.compact, ctx.form_factor);
        let (root, mut frame) = build_hero_frame(
            ctx.studio.selected_session_id,
            ctx.live,
            top,
            banner,
            (hero_node, ctx.drawer_nodes),
        );
        frame.subagents_fp = subagents_fp;
        return (root, frame);
    }
    let earliest_older_seq = ctx.inputs.loaded_events.earliest_older_seq();
    let mut history = ctx.inputs.loaded_events.into_history(&EventsRenderInputs {
        cache,
        running: ctx.inputs.running && ctx.inputs.pending.is_none(),
        files: &ctx.files,
        providers: &ctx.inputs.providers,
        tasks: &ctx.inputs.task_views,
        expanded: &ctx.inputs.expanded_groups,
        now_ms,
        subagents_fp,
    });
    if let Some(draft) = ctx.inputs.pending {
        history.nodes.push(events::pending_message(draft));
    }
    let dock_node = build_dock(composer, ctx.composer_top, ctx.inputs.cancel_action, true);
    let frame = CachedChatFrame {
        session_id: ctx.studio.selected_session_id,
        has_messages: true,
        earliest_older_seq,
        live: ctx.live,
        header: top,
        banner,
        history,
        dock: Some(dock_node),
        drawer_nodes: ctx.drawer_nodes,
        subagents_fp,
    };
    let root = assemble_stage_from_frame(&frame);
    (root, frame)
}

fn build_hero_frame(
    session_id: Option<String>,
    live: LiveDraftState,
    top: UiNode,
    banner: Option<UiNode>,
    body: (UiNode, Vec<UiNode>),
) -> (UiNode, CachedChatFrame) {
    let (hero_node, drawer_nodes) = body;
    let mut main = Vec::new();
    if let Some(row) = banner.clone() {
        main.push(row);
    }
    main.push(hero_node);
    let root = nodes::stage(vec![top.clone(), stage_body(main, drawer_nodes.clone())]);
    let frame = CachedChatFrame {
        session_id,
        has_messages: false,
        earliest_older_seq: None,
        live,
        header: top,
        banner,
        history: events::History::default(),
        dock: None,
        drawer_nodes,
        subagents_fp: 0,
    };
    (root, frame)
}

pub(crate) fn assemble_stage_from_frame(frame: &CachedChatFrame) -> UiNode {
    let mut main = Vec::new();
    if let Some(row) = &frame.banner {
        main.push(row.clone());
    }
    let mut body = vec![stream(
        frame.session_id.as_deref(),
        frame.history.with_output(&frame.live.exec),
        &frame.live,
        frame.earliest_older_seq,
    )];
    body.extend(frame.dock.iter().cloned());
    main.push(nodes::boxed(NodeStyle { flex_grow: Some(1), ..Default::default() }, body));
    nodes::stage(vec![
        frame.header.clone(),
        stage_body(main, frame.drawer_nodes.clone()),
    ])
}

#[cfg(feature = "native")]
pub(crate) async fn reload_live_drafts<H: Host>(
    host: &H,
    session_id: Option<&str>,
) -> LiveDraftState {
    let ((markdown, exec), status) = join2(
        join2(
            load_stream_draft(host, session_id),
            load_exec_stream(host, session_id),
        ),
        turn_status(host, session_id),
    )
    .await;
    LiveDraftState {
        phase: LivePhase::Running,
        detail: status.turn.detail,
        markdown,
        exec: exec.unwrap_or_default(),
    }
}

#[cfg_attr(not(all(target_arch = "wasm32", target_os = "wasi")), allow(dead_code))]
pub(crate) async fn reload_live_drafts_if_running<H: Host>(
    host: &H,
    session_id: Option<&str>,
) -> Option<LiveDraftState> {
    let ((markdown, exec), status) = join2(
        join2(
            load_stream_draft(host, session_id),
            load_exec_stream(host, session_id),
        ),
        turn_status(host, session_id),
    )
    .await;
    if !status.turn.running {
        return None;
    }
    Some(LiveDraftState {
        phase: LivePhase::Running,
        detail: status.turn.detail,
        markdown,
        exec: exec.unwrap_or_default(),
    })
}

#[cfg(all(target_arch = "wasm32", target_os = "wasi"))]
pub(crate) use history::events_fingerprint;

#[cfg_attr(not(all(target_arch = "wasm32", target_os = "wasi")), allow(dead_code))]
pub(crate) fn studio_fingerprint(studio: &StudioState) -> u64 {
    serde_json::to_vec(studio).map_or(0, |bytes| fnv1a_64(&bytes))
}

async fn load_live_drafts<H: Host>(
    host: &H,
    studio: &StudioState,
    running: bool,
) -> (Option<String>, Option<ExecStreams>) {
    if !running {
        return (None, None);
    }
    let sid = studio.selected_session_id.as_deref();
    join2(load_stream_draft(host, sid), load_exec_stream(host, sid)).await
}

#[derive(serde::Deserialize)]
struct FileSizesRes {
    files: BTreeMap<String, usize>,
}

async fn load_thread_extras<H: Host>(
    host: &H,
    studio: &StudioState,
    projects: &ProjectsView,
    has_messages: bool,
) -> Result<(BTreeMap<String, usize>, GitStatusRes), HostError> {
    if !has_messages {
        return Ok((BTreeMap::new(), GitStatusRes::default()));
    }
    let (files, git) = join2(load_files(host, studio), project_status(host, projects)).await;
    Ok((files?, git))
}

fn banner_row(message: &str) -> UiNode {
    nodes::boxed(
        NodeStyle {
            padding_x: Some(20),
            padding_y: Some(10),
            ..NodeStyle::default()
        },
        vec![banner(message)],
    )
}

fn stage_body(main: Vec<UiNode>, drawer_nodes: Vec<UiNode>) -> UiNode {
    let mut cols = vec![nodes::stage(main)];
    cols.extend(drawer_nodes);
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            flex_grow: Some(1),
            full_height: true,
            ..NodeStyle::default()
        },
        cols,
    )
}

#[derive(Default, Deserialize)]
struct ServiceStatus {
    #[serde(default)]
    active_services: Vec<String>,
    #[serde(default)]
    plugins: Vec<ServiceProvider>,
}

#[derive(Deserialize)]
struct ServiceProvider {
    #[serde(default)]
    state: String,
    #[serde(default)]
    provides: Vec<String>,
}

struct StageServices {
    file_store: bool,
    sidebar: bool,
}

impl ServiceStatus {
    fn active(&self, service: &str) -> Option<bool> {
        if !self.active_services.is_empty() {
            return Some(self.active_services.iter().any(|name| name == service));
        }
        let mut providers = self
            .plugins
            .iter()
            .filter(|plugin| plugin.provides.iter().any(|name| name == service))
            .peekable();
        providers.peek()?;
        Some(providers.any(|plugin| plugin.state == "Active"))
    }
}

async fn stage_services<H: Host>(host: &H) -> StageServices {
    let status =
        call_json::<_, _, ServiceStatus>(host, services::KERNEL_CONTROL, "status", &Value::Null)
            .await
            .unwrap_or_default();
    StageServices {
        file_store: status.active(services::FILE_STORE).unwrap_or(false),
        sidebar: status.active(compact::SIDEBAR).unwrap_or(true),
    }
}

async fn load_sessions<H: Host>(host: &H, sid: Option<&str>) -> Vec<SessionMeta> {
    let Some(id) = sid else {
        return Vec::new();
    };
    if let Ok(res) = call_json::<_, _, GetSessionRes>(
        host,
        services::SESSION,
        "get_session",
        &GetSessionReq { id: id.to_owned() },
    )
    .await
    {
        let mut sessions = Vec::new();
        if let Some(session) = res.session {
            let parent_id = session.is_subagent().then(|| session.parent_session_id.clone()).flatten();
            sessions.push(session);
            if let Some(pid) = parent_id
                && let Ok(parent) = call_json::<_, _, GetSessionRes>(
                    host,
                    services::SESSION,
                    "get_session",
                    &GetSessionReq { id: pid },
                )
                .await
                && let Some(parent_meta) = parent.session
            {
                sessions.push(parent_meta);
            }
        }
        return sessions;
    }
    call_json::<_, _, ListSessionsRes>(host, services::SESSION, "list_sessions", &Value::Null)
        .await
        .map_or_else(|_| Vec::new(), |response| response.sessions)
}

fn cached_events(
    cache: &EventsCache,
    session_id: &str,
    tail_fp: Option<(usize, u64)>,
) -> Option<LoadedEvents> {
    let guard = cache.entries();
    let cached = guard.iter().find(|entry| entry.session_id == session_id)?;
    if tail_fp.is_some() && cached.tail_fp != tail_fp {
        return None;
    }
    Some(LoadedEvents::Cached {
        session_id: session_id.to_owned(),
        earliest_seq: cached.earliest_seq,
        fingerprint: cached.fingerprint,
        tail_fp: cached.tail_fp,
        running: cached.running,
        providers_fp: cached.providers_fp,
        subagents_fp: cached.subagents_fp,
        has_events: cached.has_events,
        latest_context: cached.latest_context,
        files: cached.files.clone(),
        history: cached.history.clone(),
        events: Arc::clone(&cached.events),
    })
}

fn cached_events_by_raw(
    cache: &EventsCache,
    session_id: &str,
    fingerprint: (usize, u64),
    tail_fp: Option<(usize, u64)>,
) -> Option<LoadedEvents> {
    let guard = cache.entries();
    let cached = guard
        .iter()
        .find(|entry| entry.session_id == session_id && entry.fingerprint == fingerprint)?;
    Some(LoadedEvents::Cached {
        session_id: session_id.to_owned(),
        earliest_seq: cached.earliest_seq,
        fingerprint,
        tail_fp,
        running: cached.running,
        providers_fp: cached.providers_fp,
        subagents_fp: cached.subagents_fp,
        has_events: cached.has_events,
        latest_context: cached.latest_context,
        files: cached.files.clone(),
        history: cached.history.clone(),
        events: Arc::clone(&cached.events),
    })
}

async fn load_files<H: Host>(
    host: &H,
    studio: &StudioState,
) -> Result<BTreeMap<String, usize>, HostError> {
    let Some(session_id) = studio.selected_session_id.clone() else {
        return Ok(BTreeMap::new());
    };
    let request = SnapshotReq { session_id };
    if let Ok(response) =
        call_json::<_, _, FileSizesRes>(host, services::WORKSPACE, "file_sizes", &request).await
    {
        return Ok(response.files);
    }
    match call_json::<_, _, SnapshotRes>(host, services::WORKSPACE, "snapshot", &request).await {
        Ok(response) => Ok(response
            .files
            .into_iter()
            .map(|(path, body)| (path, body.len()))
            .collect()),
        Err(_) => Ok(BTreeMap::new()),
    }
}

async fn load_stream_draft<H: Host>(host: &H, session_id: Option<&str>) -> Option<String> {
    let session_id = session_id?;
    let request = KvGetReq {
        namespace: "loop_stream".to_owned(),
        key: session_id.to_owned(),
    };
    let response: KvGetRes = call_json(host, services::STORAGE, "kv_get", &request)
        .await
        .ok()?;
    response
        .value
        .and_then(|val| val.as_str().map(str::to_owned))
        .filter(|text| !text.is_empty())
}

async fn load_exec_stream<H: Host>(host: &H, session_id: Option<&str>) -> Option<ExecStreams> {
    let session_id = session_id?;
    let request = KvGetReq {
        namespace: "exec_stream".to_owned(),
        key: session_id.to_owned(),
    };
    let response: KvGetRes = call_json(host, services::STORAGE, "kv_get", &request)
        .await
        .ok()?;
    serde_json::from_value(response.value?).ok()
}

#[derive(Default, Deserialize)]
struct TurnStatus {
    #[serde(flatten)]
    turn: TurnStatusRes,
    cancel_action: Option<UiActionReq>,
}

async fn turn_status<H: Host>(host: &H, session_id: Option<&str>) -> TurnStatus {
    let Some(session_id) = session_id else {
        return TurnStatus::default();
    };
    let request = TurnStatusReq {
        session_id: session_id.into(),
    };
    runtime::turn_call(host, session_id, "turn_status", &request)
        .await
        .unwrap_or_default()
}

pub(crate) async fn turn_running<H: Host>(host: &H, session_id: Option<&str>) -> bool {
    turn_status(host, session_id).await.turn.running
}

async fn project_status<H: Host>(host: &H, projects: &ProjectsView) -> GitStatusRes {
    match &projects.active {
        Some(project) => projects::status(host, &project.id).await,
        None => GitStatusRes::default(),
    }
}

async fn load_activity(host: &impl Host, sid: Option<&str>) -> Option<TitleActivity> {
    let id = sid?;
    let mut response: TitleActivityRes = call_json(
        host,
        services::THREAD_TITLES,
        "activity",
        &json!({"session_id":id}),
    )
    .await
    .ok()?;
    response.sessions.remove(id)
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

fn thread_title(
    sid: Option<&str>,
    inputs: &StageInputs,
    fallback: &str,
) -> (String, Option<Box<TextMotion>>) {
    let Some(session) = inputs.sessions.iter().find(|s| Some(s.id.as_str()) == sid) else {
        return (fallback.into(), None);
    };
    let (text, motion) = title_presentation(session, inputs.activity.as_ref(), UiTone::Accent);
    let single = events::display_title(text);
    if single.is_empty() {
        (fallback.into(), None)
    } else {
        (single, motion)
    }
}

fn banner_style(message: &str) -> (&'static str, UiTone, SurfaceBg) {
    let lower = message.to_ascii_lowercase();
    let is_error = [
        "error",
        "failed",
        "invalid",
        "missing",
        "could not",
        "enter an api key",
        "unauthorized",
        "forbidden",
        "unreachable",
        "timed out",
        "http 4",
        "http 5",
    ]
    .iter()
    .any(|needle| lower.contains(needle));
    if is_error {
        return ("circle-alert", UiTone::Danger, SurfaceBg::DangerSoft);
    }
    let is_success = [
        "connected",
        "saved",
        "synced",
        "updated",
        "disconnected",
        "activated",
        "removed",
        "cleared",
        "loaded",
    ]
    .iter()
    .any(|needle| lower.starts_with(needle));
    if is_success {
        return ("circle-check", UiTone::Success, SurfaceBg::SuccessSoft);
    }
    ("triangle-alert", UiTone::Warning, SurfaceBg::WarningSoft)
}

pub(crate) fn banner(message: &str) -> UiNode {
    let (icon_name, tone, bg) = banner_style(message);
    let dismiss = Action::new("conv-banner-dismiss", "service.ui.shell", "dismiss_banner")
        .icon("x")
        .tooltip("Dismiss")
        .variant(ButtonVariant::Icon)
        .build();
    let left = nodes::row(
        8,
        vec![
            nodes::icon(icon_name, 14, tone),
            nodes::text(message, TextSize::Xs, UiTone::Default),
        ],
    );
    let style = NodeStyle {
        key: Some("conv-status-banner".to_owned()),
        axis: Axis::Horizontal,
        align: Some(Align::Center),
        justify: Some(Justify::Between),
        gap: Some(10),
        padding_x: Some(14),
        padding_y: Some(10),
        radius: Some(10),
        bg: Some(bg),
        animation: Some(nodes::menu_slide_down()),
        exit: Some(Box::new(nacho_contracts::ui::ExitMotion {
            kind: nacho_contracts::ui::ExitKind::SlideUp,
            duration_ms: 180,
            collapse: true,
            on: vec![nacho_contracts::ui::ActionMatch {
                service: "service.ui.shell".to_owned(),
                action_id: "dismiss_banner".to_owned(),
            }],
        })),
        ..NodeStyle::default()
    };
    let mut children = vec![left];
    if message == SETUP_MESSAGE {
        children.push(
            Action::new("return-to-draft", "service.ui.shell", "back")
                .label("Return to draft")
                .variant(ButtonVariant::Secondary)
                .build(),
        );
    }
    children.push(dismiss);
    nodes::boxed(style, children)
}

fn subagent_parent(studio: &StudioState, sessions: &[SessionMeta]) -> Option<(String, String)> {
    let selected = studio.selected_session_id.as_deref()?;
    let current = sessions.iter().find(|s| s.id == selected)?;
    if !current.is_subagent() {
        return None;
    }
    let parent_id = current.parent_session_id.as_deref()?;
    let parent_title = sessions
        .iter()
        .find(|s| s.id == parent_id)
        .map_or_else(|| "Parent thread".to_owned(), |s| clean_title(&s.title, 26));
    Some((parent_id.to_owned(), parent_title))
}

fn clean_title(raw: &str, max_chars: usize) -> String {
    let single = events::display_title(raw);
    if single.chars().count() <= max_chars {
        return single;
    }
    let prefix: String = single.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{prefix}…")
}

struct HeaderData<'a> {
    title: &'a str,
    text_motion: Option<Box<TextMotion>>,
    parent: Option<&'a (String, String)>,
    active: &'a RuntimeTarget,
    project: Option<&'a ProjectInfo>,
    git: &'a GitStatusRes,
    studio: &'a StudioState,
    has_messages: bool,
    header_extra: Vec<UiNode>,
}

fn header(data: HeaderData<'_>) -> UiNode {
    let left = header_identity(&data);
    let mut right = data.header_extra;
    let focus = data.studio.focused();
    right.push(
        Action::new("conv-focus", "service.ui.shell", "toggle_focus")
            .icon(if focus { "minimize" } else { "maximize" })
            .tooltip(if focus {
                "Exit focus (Esc)"
            } else {
                "Focus mode (Ctrl+Shift+F)"
            })
            .variant(ButtonVariant::Icon)
            .build(),
    );
    if data.has_messages && !focus {
        let drawer_open = is_drawer_open(&data.studio.drawer);
        right.push(right_actions(data.git, drawer_open));
    }
    let key = data
        .studio
        .selected_session_id
        .as_ref()
        .map(|id| format!("thread-heading-{id}"));
    nodes::header::bar(nodes::header::identity(key, left), right)
}

fn right_actions(git: &GitStatusRes, drawer_open: bool) -> UiNode {
    let dirty = git.total_additions + git.total_deletions > 0;
    let variant = if !dirty {
        ButtonVariant::Icon
    } else if drawer_open {
        ButtonVariant::Secondary
    } else {
        ButtonVariant::Ghost
    };
    let mut toggle = Action::new("conv-drawer-changes", "service.ui.shell", "toggle_panel")
        .icon(if dirty { "file-diff" } else { "panel-right" })
        .tooltip(if drawer_open {
            "Hide workbench"
        } else {
            "Show workbench"
        })
        .variant(variant);
    if dirty {
        toggle = toggle.label(&format!("+{} -{}", git.total_additions, git.total_deletions));
    }
    toggle.build()
}


fn preview_stream(session_id: Option<&str>) -> UiNode {
    let live = LiveDraftState {
        phase: LivePhase::Running,
        detail: Some("Starting...".to_owned()),
        markdown: None,
        exec: ExecStreams::default(),
    };
    stream(session_id, vec![events::preview_message()], &live, None)
}

fn stream(
    session_id: Option<&str>,
    mut children: Vec<UiNode>,
    live: &LiveDraftState,
    earliest_older_seq: Option<u64>,
) -> UiNode {
    let mut live_items = Vec::new();
    if let Some(text) = live.markdown.as_deref() {
        live_items.push(live_draft(text));
    }
    if live.phase == LivePhase::Running && !events::has_active_tool(&children) {
        live_items.push(running_row(live.markdown.is_some(), live.detail.as_deref()));
    }
    if !live_items.is_empty() {
        append_live_items(&mut children, live_items);
    }
    key_messages(&mut children);
    if let Some(before_seq) = earliest_older_seq {
        children.insert(0, history_loading_row(before_seq));
    }
    let inner = nodes::centered(782, 18, children);
    let on_near_start = earliest_older_seq.and_then(|before_seq| {
        let sid = session_id?;
        Some(nacho_contracts::ui::UiActionTarget {
            service: SERVICE.to_owned(),
            plugin_id: ID.to_owned(),
            action_id: "load_older_history".to_owned(),
            payload: json!({ "session_id": sid, "before_seq": before_seq }),
        })
    });
    UiNode::Scroll {
        id: "chat-scroll".to_owned(),
        style: NodeStyle {
            key: session_id.map(str::to_owned),
            axis: Axis::Vertical,
            flex_grow: Some(1),
            padding_x: Some(24),
            padding_y: Some(24),
            animation: Some(nacho_contracts::ui::AnimationSpec {
                duration_ms: 140,
                ..nodes::fade_in()
            }),
            ..NodeStyle::default()
        },
        mode: nacho_contracts::ui::ScrollMode::VirtualizedTail,
        on_near_start,
        on_near_end: None,
        children: vec![inner],
    }
}

fn history_loading_row(before_seq: u64) -> UiNode {
    nodes::boxed(
        NodeStyle {
            key: Some(format!("history-loading-before-{before_seq}")),
            axis: Axis::Horizontal,
            justify: Some(Justify::Center),
            align: Some(Align::Center),
            height: Some(44),
            ..NodeStyle::default()
        },
        vec![UiNode::Spinner {
            label: Some("Loading earlier messages…".to_owned()),
            size: Some(14),
        }],
    )
}

fn key_messages(history: &mut [UiNode]) {
    let mut users = 0;
    let mut replies = 0;
    for turn in history {
        let UiNode::Box { style, children } = turn else {
            continue;
        };
        if style.key.as_deref() == Some("user-turn") {
            style.key = Some(format!("user-turn-{users}"));
            users += 1;
        } else {
            for item in children {
                if let UiNode::Box { style, .. } = item
                    && style.key.as_deref() == Some("reply")
                {
                    style.key = Some(format!("reply-{replies}"));
                    replies += 1;
                }
            }
        }
    }
}

fn append_live_items(children: &mut Vec<UiNode>, live_items: Vec<UiNode>) {
    if let Some(UiNode::Box {
        style,
        children: last_children,
    }) = children.last_mut()
        && style.gap == Some(6)
        && style.hover_group.is_none()
    {
        last_children.extend(live_items);
        return;
    }
    children.push(nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(6),
            ..NodeStyle::default()
        },
        live_items,
    ));
}

fn live_draft(text: &str) -> UiNode {
    let mut anim = nodes::slide_up();
    anim.live = true;
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            key: Some("reply-live".to_owned()),
            hover_group: Some("assistant-live-stream".to_owned()),
            animation: Some(anim),
            ..NodeStyle::default()
        },
        vec![UiNode::Markdown {
            id: "assistant-live-stream".to_owned(),
            content: text.to_owned(),
            stream_smooth: true,
        }],
    )
}

fn running_row(streaming: bool, detail: Option<&str>) -> UiNode {
    let label = if streaming {
        "Streaming..."
    } else {
        detail
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Thinking...")
    };
    UiNode::Spinner {
        label: Some(label.to_owned()),
        size: None,
    }
}

fn dock(composer: ComposerData<'_>, composer_top: Vec<UiNode>) -> UiNode {
    build_dock(composer, composer_top, None, false)
}

fn build_dock(
    composer: ComposerData<'_>,
    composer_top: Vec<UiNode>,
    cancel: Option<UiActionReq>,
    show_pending: bool,
) -> UiNode {
    let mut surface = composer_surface(composer);
    if let Some(action) = cancel {
        bind_stop_action(&mut surface, action);
    }
    let mut children = composer_top;
    children.push(surface);
    let inner = nodes::centered(782, 8, children);
    let mut content = Vec::new();
    if show_pending {
        content.push(composer::pending_slot(composer));
    }
    content.push(inner);
    nodes::boxed(
        NodeStyle {
            key: Some("conversation-input".to_owned()),
            media: vec![
                UiMediaRule {
                    max_width: Some(599),
                    padding_x: Some(8),
                    padding_y: Some(6),
                    ..Default::default()
                },
                UiMediaRule {
                    max_height: Some(479),
                    padding_y: Some(3),
                    ..Default::default()
                },
            ],
            layout_transition: Some(Box::new(LayoutTransition {
                duration_ms: 330,
                on_action: Some("send_prompt".to_owned()),
            })),
            padding_x: Some(24),
            padding_y: Some(12),
            ..NodeStyle::default()
        },
        content,
    )
}

fn bind_stop_action(surface: &mut UiNode, action: UiActionReq) {
    let UiNode::Box { children, .. } = surface else {
        return;
    };
    for child in children {
        let UiNode::Composer { bottom_right, .. } = child else {
            continue;
        };
        for button in bottom_right {
            if let UiNode::ActionButton {
                variant: ButtonVariant::CircleStop,
                service,
                plugin_id,
                action_id,
                payload,
                ..
            } = button
            {
                *service = action.service;
                *plugin_id = action.plugin_id;
                *action_id = action.action_id;
                *payload = action.payload;
                return;
            }
        }
    }
}

fn header_title(data: &HeaderData<'_>) -> UiNode {
    if !data.has_messages {
        let label = data
            .project
            .and_then(|p| p.git_branch.as_deref())
            .unwrap_or(data.title);
        return nodes::header::title(label);
    }
    let label = nodes::header::title(data.title);
    let Some(id) = &data.studio.selected_session_id else {
        return label;
    };
    nodes::boxed(
        NodeStyle {
            key: Some(format!("header-title-{id}")),
            text_motion: data.text_motion.clone(),
            ..Default::default()
        },
        vec![label],
    )
}

fn parent_action(parent_id: &str, parent_title: &str) -> UiNode {
    Action::new("conv-back-parent", "service.ui.shell", "select_session")
        .icon("arrow-left")
        .label(parent_title)
        .tooltip("Back to parent thread")
        .variant(ButtonVariant::Ghost)
        .payload(json!({ "session_id": parent_id }))
        .build()
}

fn header_identity(data: &HeaderData<'_>) -> Vec<UiNode> {
    let project_name = data
        .project
        .map_or("No workspace", |project| project.name.as_str());
    let mut left = Vec::new();
    if !data.studio.sidebar_open || data.studio.focused() {
        left.push(UiNode::WindowControls);
    }
    if let Some((parent_id, parent_title)) = data.parent {
        left.push(parent_action(parent_id, parent_title));
        left.push(nodes::header::detail(vec![
            nodes::text("/", TextSize::Sm, UiTone::Muted),
            nodes::badge("Subagent", UiTone::Accent),
        ]));
    } else {
        left.push(nodes::header::detail(vec![
            nodes::icon("folder", 13, UiTone::Muted),
            nodes::text(project_name, TextSize::Sm, UiTone::Muted),
            nodes::text("/", TextSize::Sm, UiTone::Muted),
        ]));
    }
    left.push(header_title(data));
    if data.has_messages {
        left.push(nodes::header::detail(vec![nodes::badge(
            data.active.label.as_str(),
            UiTone::Muted,
        )]));
    }
    left
}

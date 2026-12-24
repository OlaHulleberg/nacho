mod changes;
mod files;
mod tabs;

use nacho_contracts::projects::{GitStatusRes, ProjectInfo};
use nacho_contracts::protocol::ParallelCall;
use nacho_contracts::runtime::ComputeStatus;
use nacho_contracts::storage::KvGetRes;
use nacho_contracts::ui::{
    AnimationEasing, AnimationKind, AnimationSpec, Axis, NodeStyle, TextSize, UiClientContext,
    UiClientRequest, UiNode, UiSurface, UiTone, UiViewport,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::agents::{self, AgentsView};
use crate::api::PRIORITY;
use crate::cache::{self, COMPUTE_STATUS_TTL_MS, CachedEntry, GIT_STATUS_TTL_MS, RefreshKind};
use crate::clock;
use crate::compute;
use crate::host::{Host, HostError, call_json, decode, encode};
use crate::lineage;
use crate::manifest::{CACHE_NAMESPACE, ID, SERVICE};
use crate::nodes;
use crate::projects::{self, ProjectView};
use crate::state::{self, StudioState};

pub(crate) const SURFACE_ID: &str = "nacho.ui.workbench.right-drawer";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum LoadMode {
    Swr,
    Force,
}

struct DrawerContext {
    view: ProjectView,
    local_status: Option<GitStatusRes>,
    remote_status: Option<GitStatusRes>,
    compute: ComputeStatus,
    agents_view: AgentsView,
    git_loading: bool,
}

impl DrawerContext {
    fn status(&self) -> Option<&GitStatusRes> {
        self.remote_status.as_ref().or(self.local_status.as_ref())
    }

    fn remote_dirty(&self) -> usize {
        self.remote_status.as_ref().map_or(0, |git| git.files.len())
    }
}

struct InitialBatch {
    changes_expanded: bool,
    extra_tabs: Vec<DrawerTabExt>,
    view: ProjectView,
    raw_sessions: Option<Value>,
    raw_tasks: Option<Value>,
    cached_compute: Option<CachedEntry<ComputeStatus>>,
    cached_remote_git: Option<CachedEntry<GitStatusRes>>,
}

struct GitResolveCtx<'a> {
    now: u64,
    mode: LoadMode,
    needs_git: bool,
    session_id: Option<&'a str>,
}

#[derive(Debug, Clone, Deserialize)]
struct DrawerTabExt {
    id: String,
    label: String,
    icon: String,
    slot: String,
}

#[derive(Debug, Default, Deserialize)]
struct ShellExtRes {
    #[serde(default)]
    drawer_tabs: Vec<DrawerTabExt>,
}

#[derive(Debug, Default, Deserialize)]
struct RenderSlotRes {
    #[serde(default)]
    nodes: Vec<UiNode>,
}

pub(crate) fn needs_git_status(drawer: &str) -> bool {
    matches!(drawer, "changes" | "diff")
}

pub(crate) async fn render<H: Host>(
    host: &H,
    mode: LoadMode,
    client_context: Option<UiClientContext>,
) -> Result<Value, HostError> {
    let mut studio = state::load(host).await?;
    if matches!(
        client_context.as_ref().map(|context| context.viewport),
        Some(UiViewport::Compact | UiViewport::Medium)
    ) {
        studio.use_page();
    }
    if studio.closed() {
        return surface(nodes::boxed(NodeStyle::default(), Vec::new()));
    }
    let batch = load_initial_batch(host, &studio).await;
    if !studio.compact {
        studio.changes_expanded = batch.changes_expanded;
    }
    let extra_tabs = batch.extra_tabs.clone();
    if !builtin(&studio.drawer) && !extra_tabs.iter().any(|tab| studio.drawer_is(&tab.id)) {
        studio.drawer = state::CHANGES.to_owned();
    }
    let ctx = load_drawer_context(host, &studio, batch, mode).await;
    let dirty = ctx.status().map_or(0, |git| git.files.len());
    let body = body(host, &studio, &ctx, &extra_tabs, client_context).await;
    let frame_children = vec![
        tabs::header(&studio, dirty, ctx.agents_view.active_count, &extra_tabs),
        body,
    ];
    if studio.compact {
        surface(nodes::page(frame_children))
    } else {
        surface(nodes::frame(frame_children))
    }
}

fn surface(root: UiNode) -> Result<Value, HostError> {
    encode(&UiSurface {
        id: SURFACE_ID.to_owned(),
        plugin_id: ID.to_owned(),
        service: SERVICE.to_owned(),
        priority: PRIORITY,
        root,
    })
}

fn builtin(id: &str) -> bool {
    matches!(id, "changes" | "files" | "agents")
}

pub(crate) async fn is_valid_drawer<H: Host>(host: &H, drawer: &str) -> bool {
    builtin(drawer)
        || load_extra_tabs(host)
            .await
            .iter()
            .any(|tab| tab.id == drawer)
}

async fn load_extra_tabs<H: Host>(host: &H) -> Vec<DrawerTabExt> {
    let raw = host
        .call("service.ui.shell", "list_extensions", Value::Null)
        .await
        .ok();
    parse_extra_tabs(raw)
}

fn parse_extra_tabs(raw: Option<Value>) -> Vec<DrawerTabExt> {
    raw.and_then(|value| decode::<ShellExtRes>(value).ok())
        .map_or_else(Vec::new, |ext| ext.drawer_tabs)
        .into_iter()
        .filter(|t| !builtin(&t.id) && !t.id.is_empty() && t.id != "closed")
        .collect()
}

fn parse_bool_kv(raw: Option<Value>) -> bool {
    raw.and_then(|value| decode::<KvGetRes>(value).ok())
        .and_then(|res| res.value)
        .and_then(|value| value.as_bool())
        .unwrap_or(false)
}

async fn load_initial_batch<H: Host>(host: &H, studio: &StudioState) -> InitialBatch {
    let sid = studio.selected_session_id.as_deref();
    let mut calls = vec![
        cache::kv_get_call(state::NAMESPACE, state::CHANGES_EXPANDED_KEY.to_owned()),
        ParallelCall {
            service: "service.ui.shell".to_owned(),
            method: "list_extensions".to_owned(),
            input: Value::Null,
        },
        projects::load_call(sid),
        agents::sessions_call(),
        agents::tasks_call(),
    ];
    if let Some(session_id) = sid {
        calls.push(cache::kv_get_call(
            CACHE_NAMESPACE,
            cache::compute_key(session_id),
        ));
        calls.push(cache::kv_get_call(
            CACHE_NAMESPACE,
            cache::remote_git_key(session_id),
        ));
    }
    let mut results = cache::call_parallel_or_seq(host, calls).await.into_iter();
    let changes_expanded = parse_bool_kv(results.next().flatten());
    let extra_tabs = parse_extra_tabs(results.next().flatten());
    let view = projects::parse_loaded(sid, results.next().flatten());
    let raw_sessions = results.next().flatten();
    let raw_tasks = results.next().flatten();
    let cached_compute = cache::decode_kv_entry(results.next().flatten());
    let cached_remote_git = cache::decode_kv_entry(results.next().flatten());
    InitialBatch {
        changes_expanded,
        extra_tabs,
        view,
        raw_sessions,
        raw_tasks,
        cached_compute,
        cached_remote_git,
    }
}

async fn load_drawer_context<H: Host>(
    host: &H,
    studio: &StudioState,
    batch: InitialBatch,
    mode: LoadMode,
) -> DrawerContext {
    let sid = studio.selected_session_id.as_deref();
    let now = clock::now_ms();
    let needs_git = needs_git_status(&studio.drawer);
    let (compute, compute_loading) =
        resolve_compute(host, sid, batch.cached_compute, now, mode).await;
    let cached_local = match batch.view.active.as_ref() {
        Some(project) => cache::get_entry(host, &cache::local_git_key(&project.id)).await,
        None => None,
    };
    let resolve_ctx = GitResolveCtx {
        now,
        mode,
        needs_git,
        session_id: sid,
    };
    let (local_status, local_loading) =
        resolve_local_git(host, batch.view.active.as_ref(), cached_local, &resolve_ctx).await;
    let (remote_status, remote_loading) =
        resolve_remote_git(host, &compute, batch.cached_remote_git, &resolve_ctx).await;
    let agents_view =
        agents::load_from_batch(host, studio, batch.raw_sessions, batch.raw_tasks).await;
    let git_loading =
        local_loading || remote_loading || (needs_git && compute_loading && local_status.is_none());
    DrawerContext {
        view: batch.view,
        local_status,
        remote_status,
        compute,
        agents_view,
        git_loading,
    }
}

async fn resolve_compute<H: Host>(
    host: &H,
    session_id: Option<&str>,
    cached: Option<CachedEntry<ComputeStatus>>,
    now: u64,
    mode: LoadMode,
) -> (ComputeStatus, bool) {
    let Some(sid) = session_id else {
        return (ComputeStatus::default(), false);
    };
    if mode == LoadMode::Swr {
        if let Some(entry) = cached {
            if entry.is_fresh(now, COMPUTE_STATUS_TTL_MS) {
                return (entry.value, false);
            }
            if cache::schedule_refresh(host, RefreshKind::Compute, sid, Some(sid)).await {
                return (entry.value, false);
            }
        } else if cache::schedule_refresh(host, RefreshKind::Compute, sid, Some(sid)).await {
            return (ComputeStatus::default(), true);
        }
    }
    let live = compute::load_status_live(host, sid).await;
    cache::put_entry(host, &cache::compute_key(sid), &live).await;
    (live, false)
}

async fn resolve_local_git<H: Host>(
    host: &H,
    project: Option<&ProjectInfo>,
    cached: Option<CachedEntry<GitStatusRes>>,
    ctx: &GitResolveCtx<'_>,
) -> (Option<GitStatusRes>, bool) {
    let Some(project) = project else {
        return (None, false);
    };
    if !ctx.needs_git {
        return (cached.map(|entry| entry.value), false);
    }
    if ctx.mode == LoadMode::Swr {
        if let Some(entry) = cached {
            if entry.is_fresh(ctx.now, GIT_STATUS_TTL_MS) {
                return (Some(entry.value), false);
            }
            if cache::schedule_refresh(host, RefreshKind::LocalGit, &project.id, ctx.session_id)
                .await
            {
                return (Some(entry.value), false);
            }
        } else if cache::schedule_refresh(host, RefreshKind::LocalGit, &project.id, ctx.session_id)
            .await
        {
            return (None, true);
        }
    }
    let live = projects::git_status_by_id(host, &project.id).await;
    if let Some(ref status) = live {
        cache::put_entry(host, &cache::local_git_key(&project.id), status).await;
    }
    (live, false)
}

async fn resolve_remote_git<H: Host>(
    host: &H,
    compute_status: &ComputeStatus,
    cached: Option<CachedEntry<GitStatusRes>>,
    ctx: &GitResolveCtx<'_>,
) -> (Option<GitStatusRes>, bool) {
    let Some(sid) = ctx.session_id.filter(|_| compute::is_remote(compute_status)) else {
        return (None, false);
    };
    if !ctx.needs_git {
        return (
            cached
                .map(|entry| entry.value)
                .filter(|git| !git.files.is_empty()),
            false,
        );
    }
    if ctx.mode == LoadMode::Swr {
        if let Some(entry) = cached {
            if entry.is_fresh(ctx.now, GIT_STATUS_TTL_MS) {
                return ((!entry.value.files.is_empty()).then_some(entry.value), false);
            }
            if cache::schedule_refresh(host, RefreshKind::RemoteGit, sid, Some(sid)).await {
                return ((!entry.value.files.is_empty()).then_some(entry.value), false);
            }
        } else if cache::schedule_refresh(host, RefreshKind::RemoteGit, sid, Some(sid)).await {
            return (None, true);
        }
    }
    let live = compute::remote_git_status_live(host, sid).await;
    cache::put_entry(host, &cache::remote_git_key(sid), &live).await;
    ((!live.files.is_empty()).then_some(live), false)
}

async fn body<H: Host>(
    host: &H,
    studio: &StudioState,
    ctx: &DrawerContext,
    extra_tabs: &[DrawerTabExt],
    client_context: Option<UiClientContext>,
) -> UiNode {
    let custom_tab = extra_tabs.iter().find(|t| studio.drawer_is(&t.id));
    let mut children = tab_content(host, studio, ctx, custom_tab, client_context).await;
    let selected = studio.selected_session_id.as_deref();
    if let Some(runtime) = compute::section(host, selected, &ctx.compute, ctx.remote_dirty()).await
    {
        if !children.is_empty() {
            children.push(UiNode::Divider);
        }
        children.push(runtime);
    }
    let agents = &ctx.agents_view;
    if custom_tab.is_none() && !studio.drawer_is("agents") && agents.lineage.has_any() {
        children.push(UiNode::Divider);
        children.push(lineage::section(
            &agents.lineage,
            &agents.icons,
            Some(studio),
        ));
    }
    UiNode::Scroll {
        id: format!("drawer-scroll-{}", studio.drawer),
        style: NodeStyle {
            key: Some(format!("drawer-scroll-{}", studio.drawer)),
            flex_grow: studio.compact.then_some(1),
            axis: Axis::Vertical,
            padding_x: Some(12),
            padding_y: Some(8),
            gap: Some(8),
            animation: Some(AnimationSpec {
                kind: AnimationKind::FadeIn,
                duration_ms: 140,
                easing: AnimationEasing::EaseOut,
                repeat: false,
                live: false,
            }),
            ..NodeStyle::default()
        },
        mode: nacho_contracts::ui::ScrollMode::Standard,
        on_near_start: None,
        on_near_end: None,
        children,
    }
}

async fn tab_content<H: Host>(
    host: &H,
    studio: &StudioState,
    ctx: &DrawerContext,
    custom_tab: Option<&DrawerTabExt>,
    client_context: Option<UiClientContext>,
) -> Vec<UiNode> {
    if let Some(extra) = custom_tab {
        let nodes = call_json::<_, _, RenderSlotRes>(
            host,
            "service.ui.shell",
            "render_slot",
            &UiClientRequest {
                request: json!({ "slot": extra.slot }),
                client_context,
            },
        )
        .await
        .map_or_else(|_| Vec::new(), |res| res.nodes);
        return if nodes.is_empty() {
            vec![hint("No content available for this tab.")]
        } else {
            nodes
        };
    }
    match studio.drawer.as_str() {
        "files" => files::panel(host, studio, ctx).await,
        "agents" => agents::panel(&ctx.agents_view, studio),
        _ => {
            let mut changes = changes::panel(host, studio, ctx).await;
            changes.extend(compute::pending_changes(&ctx.compute, ctx.remote_dirty()));
            changes
        }
    }
}

fn hint(message: &str) -> UiNode {
    nodes::text(message, TextSize::Sm, UiTone::Muted)
}

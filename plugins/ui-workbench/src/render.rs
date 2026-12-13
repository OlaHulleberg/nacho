mod changes;
mod files;
mod tabs;

use nacho_contracts::projects::GitStatusRes;
use nacho_contracts::runtime::ComputeStatus;
use nacho_contracts::ui::{Axis, NodeStyle, TextSize, UiNode, UiSurface, UiTone};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::agents::{self, AgentsView};
use crate::api::PRIORITY;
use crate::compute;
use crate::host::{Host, HostError, call_json, encode};
use crate::lineage;
use crate::manifest::{ID, SERVICE};
use crate::nodes;
use crate::projects::{self, ProjectView};
use crate::state::{self, StudioState};

pub(crate) const SURFACE_ID: &str = "nacho.ui.workbench.right-drawer";

struct DrawerContext {
    view: ProjectView,
    local_status: Option<GitStatusRes>,
    remote_status: Option<GitStatusRes>,
    compute: ComputeStatus,
    agents_view: AgentsView,
}

impl DrawerContext {
    fn status(&self) -> Option<&GitStatusRes> {
        self.remote_status.as_ref().or(self.local_status.as_ref())
    }

    fn remote_dirty(&self) -> usize {
        self.remote_status.as_ref().map_or(0, |git| git.files.len())
    }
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

pub(crate) async fn render<H: Host>(host: &H) -> Result<Value, HostError> {
    let mut studio = state::load(host).await?;
    if studio.closed() {
        return surface(nodes::boxed(NodeStyle::default(), Vec::new()));
    }
    studio.changes_expanded = state::load_changes_expanded(host).await;
    let ctx = load_drawer_context(host, &studio).await;
    let extra_tabs = load_extra_tabs(host).await;
    if !builtin(&studio.drawer) && !extra_tabs.iter().any(|tab| studio.drawer_is(&tab.id)) {
        studio.drawer = state::CHANGES.to_owned();
    }
    let dirty = ctx.status().map_or(0, |git| git.files.len());
    let body = body(host, &studio, &ctx, &extra_tabs).await;
    let frame_children = vec![
        tabs::header(&studio, dirty, ctx.agents_view.active_count, &extra_tabs),
        body,
    ];
    surface(nodes::frame(frame_children))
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
    call_json::<_, _, ShellExtRes>(host, "service.ui.shell", "list_extensions", &Value::Null)
        .await
        .map_or_else(|_| Vec::new(), |ext| ext.drawer_tabs)
        .into_iter()
        .filter(|t| !builtin(&t.id) && !t.id.is_empty() && t.id != "closed")
        .collect()
}

async fn load_drawer_context<H: Host>(host: &H, studio: &StudioState) -> DrawerContext {
    let view = projects::load(host, studio.selected_session_id.as_deref()).await;
    let compute_status = compute::load_status(host, studio.selected_session_id.as_deref()).await;
    let local_status = match &view.active {
        Some(project) => projects::git_status(host, project).await,
        None => None,
    };
    let remote_status = if compute::is_remote(&compute_status)
        && let Some(sid) = studio.selected_session_id.as_deref()
    {
        let remote = compute::remote_git_status(host, sid).await;
        (!remote.files.is_empty()).then_some(remote)
    } else {
        None
    };
    DrawerContext {
        view,
        local_status,
        remote_status,
        compute: compute_status,
        agents_view: agents::load(host, studio).await,
    }
}

async fn body<H: Host>(
    host: &H,
    studio: &StudioState,
    ctx: &DrawerContext,
    extra_tabs: &[DrawerTabExt],
) -> UiNode {
    let custom_tab = extra_tabs.iter().find(|t| studio.drawer_is(&t.id));
    let mut children = tab_content(host, studio, ctx, custom_tab).await;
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
        children.push(lineage::section(&agents.lineage, &agents.icons, selected));
    }
    UiNode::Scroll {
        id: format!("drawer-scroll-{}", studio.drawer),
        style: NodeStyle {
            axis: Axis::Vertical,
            padding_x: Some(12),
            padding_y: Some(8),
            gap: Some(8),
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
) -> Vec<UiNode> {
    if let Some(extra) = custom_tab {
        let nodes = call_json::<_, _, RenderSlotRes>(
            host,
            "service.ui.shell",
            "render_slot",
            &json!({ "slot": extra.slot }),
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

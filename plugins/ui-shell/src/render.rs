use nacho_contracts::ui::{UiNode, UiSurface};
use serde_json::Value;

use crate::api::PRIORITY;
use crate::extensions;
use crate::host::{Host, HostError, encode};
use crate::manifest::{ID, SERVICE};
use crate::nodes;
use crate::state;

pub(crate) const SURFACE_ID: &str = "nacho.ui.shell.window-root";

pub(crate) async fn render<H: Host>(host: &H) -> Result<Value, HostError> {
    let studio = state::load(host).await.unwrap_or_default();
    let meta = extensions::load_slot_meta(host).await.unwrap_or_default();
    let main_slot = resolve_main_slot_from_views(&meta.views, &studio.active_view);
    let left_nodes = extensions::render_slot_with_meta(host, &meta, "left_rail").await;
    let main_nodes = extensions::render_slot_with_meta(host, &meta, &main_slot).await;
    let bar_nodes = extensions::render_slot_with_meta(host, &meta, "status_bar").await;
    let overlay_nodes = extensions::render_slot_with_meta(host, &meta, "overlay").await;
    encode(&assemble_surface(
        visible_rail(&studio, left_nodes, &main_nodes),
        main_nodes,
        bar_nodes,
        overlay_nodes,
    ))
}

pub(crate) fn visible_rail(studio: &state::StudioState, left: Vec<UiNode>, main: &[UiNode]) -> Vec<UiNode> {
    if studio.focused() && !main.is_empty() {
        Vec::new()
    } else {
        left
    }
}

pub(crate) fn assemble_surface(
    mut left_nodes: Vec<UiNode>,
    main_nodes: Vec<UiNode>,
    bar_nodes: Vec<UiNode>,
    mut overlay_nodes: Vec<UiNode>,
) -> UiSurface {
    for node in &mut left_nodes {
        if let UiNode::Box { children, .. } = node {
            overlay_nodes.extend(children.extract_if(.., |child| matches!(child, UiNode::Overlay { .. })));
        }
    }
    let mut stage_children = Vec::new();
    if let Some(main) = nodes::wrap_nodes(main_nodes) {
        stage_children.push(main);
    }
    if let Some(bar) = nodes::wrap_nodes(bar_nodes) {
        stage_children.push(bar);
    }
    let mut root_children: Vec<UiNode> = Vec::new();
    if let Some(left) = nodes::wrap_nodes(left_nodes) {
        root_children.push(left);
    }
    root_children.push(nodes::stage(stage_children));
    root_children.extend(
        overlay_nodes
            .into_iter()
            .filter(|n| !matches!(n, UiNode::Spacer)),
    );
    UiSurface {
        id: SURFACE_ID.to_owned(),
        plugin_id: ID.to_owned(),
        service: SERVICE.to_owned(),
        priority: PRIORITY,
        root: nodes::root(root_children),
    }
}

pub(crate) fn resolve_main_slot_from_views(
    views: &[extensions::ViewExtension],
    active_view: &str,
) -> String {
    views
        .iter()
        .find(|view| view.id == active_view && !view.slot.trim().is_empty())
        .map(|view| view.slot.clone())
        .unwrap_or_else(|| "center_stage".to_owned())
}

use std::future::Future;

use nacho_contracts::ui::{UiNode, UiSurface};
use serde_json::Value;

use crate::api::{BUILTIN_VIEWS, PRIORITY};
use crate::extensions::{self, CachedSlotMeta};
use crate::host::{Host, HostError, encode};
use crate::manifest::{ID, SERVICE};
use crate::nodes;
use crate::state::{self, StudioState};

pub(crate) const SURFACE_ID: &str = "nacho.ui.shell.window-root";
const CENTER: &str = "center_stage";

pub(crate) async fn render<H: Host>(host: &H) -> Result<Value, HostError> {
    let meta = extensions::load_slot_meta(host).await?;
    let surface = window(host, &meta, |slot| {
        extensions::render_slot_with_meta(host, &meta, slot)
    })
    .await?;
    encode(&surface)
}

pub(crate) async fn window<'a, H: Host, F: Future<Output = Vec<UiNode>>>(
    host: &H,
    meta: &'a CachedSlotMeta,
    slot: impl Fn(&'a str) -> F,
) -> Result<UiSurface, HostError> {
    let mut studio = state::load(host).await.unwrap_or_default();
    let selected = meta
        .views
        .iter()
        .find(|view| view.id == studio.active_view && !view.slot.trim().is_empty());
    let mut main = match selected {
        Some(view) => slot(&view.slot).await,
        None if BUILTIN_VIEWS.contains(&studio.active_view.as_str()) => slot(CENTER).await,
        None => Vec::new(),
    };
    if !BUILTIN_VIEWS.contains(&studio.active_view.as_str()) && !has_content(&main) {
        studio = state::forget_views(host, std::slice::from_ref(&studio.active_view)).await?;
        main = slot(CENTER).await;
    }
    Ok(assemble_surface(
        &studio,
        slot("left_rail").await,
        main,
        slot("status_bar").await,
        slot("overlay").await,
    ))
}

fn has_content(nodes: &[UiNode]) -> bool {
    nodes
        .iter()
        .any(|node| !matches!(node, UiNode::Spacer | UiNode::Overlay { .. }))
}

fn assemble_surface(
    studio: &StudioState,
    mut left: Vec<UiNode>,
    mut main: Vec<UiNode>,
    mut bar: Vec<UiNode>,
    overlays: Vec<UiNode>,
) -> UiSurface {
    let mut layers = Vec::new();
    nodes::lift_overlays(&mut main, &mut layers);
    nodes::lift_overlays(&mut bar, &mut layers);
    layers.extend(overlays);
    nodes::lift_overlays(&mut left, &mut layers);
    let mut children = Vec::new();
    if !studio.focused() || !has_content(&main) {
        children.extend(nodes::rail(left, studio.sidebar_open));
    }
    children.push(nodes::stage(&studio.active_view, main, bar));
    children.extend(nodes::overlay_stack(layers));
    UiSurface {
        id: SURFACE_ID.to_owned(),
        plugin_id: ID.to_owned(),
        service: SERVICE.to_owned(),
        priority: PRIORITY,
        root: nodes::root(children),
    }
}

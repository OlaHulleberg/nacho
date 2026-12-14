use std::collections::BTreeMap;
use std::sync::Mutex;

use nacho_contracts::ui::{UiNode, UiSurface};
use serde_json::Value;

use crate::api::{BUILTIN_VIEWS, PRIORITY};
use crate::cache::SlotCache;
use crate::extensions::{self, CachedSlotMeta};
use crate::host::{Host, HostError, encode};
use crate::manifest::{ID, SERVICE};
use crate::nodes;
use crate::state::{self, StudioState};

pub(crate) const SURFACE_ID: &str = "nacho.ui.shell.window-root";
const CENTER: &str = "center_stage";
const LEFT_RAIL: &str = "left_rail";
const STATUS_BAR: &str = "status_bar";
const OVERLAY: &str = "overlay";

pub(crate) async fn render<H: Host>(host: &H) -> Result<Value, HostError> {
    let meta = extensions::load_slot_meta(host).await?;
    let surface = window_uncached(host, &meta).await?;
    encode(&surface)
}

async fn window_uncached<H: Host>(host: &H, meta: &CachedSlotMeta) -> Result<UiSurface, HostError> {
    let mut studio = state::load(host).await.unwrap_or_default();
    let main_slot = resolve_main_slot(&studio, meta);
    let mut slots = vec![LEFT_RAIL, STATUS_BAR, OVERLAY];
    if let Some(slot) = main_slot
        && !slots.contains(&slot)
    {
        slots.push(slot);
    }
    let mut rendered = extensions::render_slots_with_meta(host, meta, &slots).await;
    let mut main = main_slot
        .and_then(|slot| rendered.remove(slot))
        .unwrap_or_default();
    if !BUILTIN_VIEWS.contains(&studio.active_view.as_str()) && !has_content(&main) {
        studio = state::forget_views(host, std::slice::from_ref(&studio.active_view)).await?;
        main = extensions::render_slot_with_meta(host, meta, CENTER).await;
    }
    Ok(assemble_surface(
        &studio,
        rendered.remove(LEFT_RAIL).unwrap_or_default(),
        main,
        rendered.remove(STATUS_BAR).unwrap_or_default(),
        rendered.remove(OVERLAY).unwrap_or_default(),
    ))
}

pub(crate) async fn window_cached<H: Host>(
    host: &H,
    meta: &CachedSlotMeta,
    cache: &Mutex<SlotCache>,
    version: u64,
) -> Result<UiSurface, HostError> {
    let mut studio = state::load(host).await.unwrap_or_default();
    let main_slot = resolve_main_slot(&studio, meta);
    let mut wanted = vec![LEFT_RAIL, STATUS_BAR, OVERLAY];
    if let Some(slot) = main_slot
        && !wanted.contains(&slot)
    {
        wanted.push(slot);
    }
    let mut resolved = resolve_slots_cached(host, meta, cache, version, &wanted).await;
    let mut main = main_slot
        .and_then(|slot| resolved.remove(slot))
        .unwrap_or_default();
    if !BUILTIN_VIEWS.contains(&studio.active_view.as_str()) && !has_content(&main) {
        studio = state::forget_views(host, std::slice::from_ref(&studio.active_view)).await?;
        main = resolve_slots_cached(host, meta, cache, version, &[CENTER])
            .await
            .remove(CENTER)
            .unwrap_or_default();
    }
    Ok(assemble_surface(
        &studio,
        resolved.remove(LEFT_RAIL).unwrap_or_default(),
        main,
        resolved.remove(STATUS_BAR).unwrap_or_default(),
        resolved.remove(OVERLAY).unwrap_or_default(),
    ))
}

async fn resolve_slots_cached<H: Host>(
    host: &H,
    meta: &CachedSlotMeta,
    cache: &Mutex<SlotCache>,
    version: u64,
    wanted: &[&str],
) -> BTreeMap<String, Vec<UiNode>> {
    let mut resolved = BTreeMap::new();
    let mut dirty = Vec::new();
    {
        let guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        for &slot in wanted {
            if let Some(nodes) = guard.slot_if_clean(slot) {
                resolved.insert(slot.to_owned(), nodes);
            } else {
                dirty.push(slot);
            }
        }
    }
    if dirty.is_empty() {
        return resolved;
    }
    let fresh = extensions::render_slots_with_meta(host, meta, &dirty).await;
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    for (slot, nodes) in fresh {
        guard.store_slot(version, &slot, nodes.clone());
        resolved.insert(slot, nodes);
    }
    resolved
}

fn resolve_main_slot<'a>(studio: &StudioState, meta: &'a CachedSlotMeta) -> Option<&'a str> {
    let selected = meta
        .views
        .iter()
        .find(|view| view.id == studio.active_view && !view.slot.trim().is_empty());
    match selected {
        Some(view) => Some(view.slot.as_str()),
        None if BUILTIN_VIEWS.contains(&studio.active_view.as_str()) => Some(CENTER),
        None => None,
    }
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

use std::collections::BTreeMap;
use std::sync::Mutex;

use nacho_contracts::ui::{UiClientRequest, UiNode, UiRenderReq, UiSurface, UiViewport};

use crate::api::{BUILTIN_VIEWS, PRIORITY};
use crate::cache::{RenderKey, SlotCache};
use crate::extensions::{self, CachedSlotMeta, RenderSlotReq, RenderSlotRes};
use crate::host::{Host, HostError};
use crate::manifest::{ID, SERVICE};
use crate::nodes;
use crate::state::{self, StudioState};

pub(crate) const SURFACE_ID: &str = "nacho.ui.shell.window-root";
const STARTUP: &str = "startup";
const CENTER: &str = "center_stage";
const LEFT_RAIL: &str = "left_rail";
const STATUS_BAR: &str = "status_bar";
const OVERLAY: &str = "overlay";

async fn load_meta<H: Host>(
    host: &H,
    cached: Option<CachedSlotMeta>,
) -> Result<CachedSlotMeta, HostError> {
    match cached {
        Some(meta) => Ok(meta),
        None => extensions::load_slot_meta(host).await,
    }
}

pub(crate) async fn window<H: Host>(
    host: &H,
    cache: &Mutex<SlotCache>,
    req: UiRenderReq,
) -> Result<UiSurface, HostError> {
    let (key, cached) = {
        let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        guard.apply_render_req(&req);
        (
            guard.render_key(req.client_context.as_ref()),
            guard.cached_meta(),
        )
    };
    let meta = load_meta(host, cached).await?;
    let surface = window_cached(host, &meta, cache, key).await?;
    cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .finish_render(key.version, meta);
    Ok(surface)
}

async fn window_cached<H: Host>(
    host: &H,
    meta: &CachedSlotMeta,
    cache: &Mutex<SlotCache>,
    key: RenderKey<'_>,
) -> Result<UiSurface, HostError> {
    if meta.providers.iter().any(|p| p.slot == STARTUP) {
        let mut startup = resolve_slots_cached(host, meta, cache, key, &[STARTUP])
            .await
            .remove(STARTUP)
            .unwrap_or_default();
        if has_content(&startup) {
            startup.retain(|node| !matches!(node, UiNode::Spacer));
            let mut layers = Vec::new();
            nodes::lift_overlays(&mut startup, &mut layers);
            let overlays = resolve_slots_cached(host, meta, cache, key, &[OVERLAY]).await;
            layers.extend(overlays.into_values().flatten());
            startup.extend(nodes::overlay_stack(layers));
            return Ok(surface(startup));
        }
    }
    let mut studio = state::load(host).await.unwrap_or_default();
    let main_slot = resolve_main_slot(&studio, meta);
    let mut wanted = vec![LEFT_RAIL, STATUS_BAR, OVERLAY];
    if let Some(slot) = main_slot
        && !wanted.contains(&slot)
    {
        wanted.push(slot);
    }
    let mut resolved = resolve_slots_cached(host, meta, cache, key, &wanted).await;
    let mut main = main_slot
        .and_then(|slot| resolved.remove(slot))
        .unwrap_or_default();
    if !BUILTIN_VIEWS.contains(&studio.active_view.as_str()) && !has_content(&main) {
        studio = state::forget_views(host, std::slice::from_ref(&studio.active_view)).await?;
        main = resolve_slots_cached(host, meta, cache, key, &[CENTER])
            .await
            .remove(CENTER)
            .unwrap_or_default();
    }
    let history = crate::nav::reconcile(host, &studio).await?;
    let compact = key
        .client_context
        .is_some_and(|client| matches!(client.viewport, UiViewport::Compact | UiViewport::Medium));
    Ok(assemble_surface(
        (&studio, compact, &history),
        resolved.remove(LEFT_RAIL).unwrap_or_default(),
        main,
        resolved.remove(STATUS_BAR).unwrap_or_default(),
        resolved.remove(OVERLAY).unwrap_or_default(),
    ))
}

pub(crate) async fn single_slot<H: Host>(
    host: &H,
    cache: &Mutex<SlotCache>,
    req: UiClientRequest<RenderSlotReq>,
) -> Result<RenderSlotRes, HostError> {
    let slot = req.request.slot.as_str();
    let (key, cached) = {
        let guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        let key = guard.render_key(req.client_context.as_ref());
        if let Some(nodes) = guard.slot_if_clean(key, slot) {
            return Ok(RenderSlotRes { nodes });
        }
        (key, guard.cached_meta())
    };
    let meta = load_meta(host, cached).await?;
    let nodes = resolve_slots_cached(host, &meta, cache, key, &[slot])
        .await
        .remove(slot)
        .unwrap_or_default();
    Ok(RenderSlotRes { nodes })
}

async fn resolve_slots_cached<H: Host>(
    host: &H,
    meta: &CachedSlotMeta,
    cache: &Mutex<SlotCache>,
    key: RenderKey<'_>,
    wanted: &[&str],
) -> BTreeMap<String, Vec<UiNode>> {
    let mut resolved = BTreeMap::new();
    let mut dirty = Vec::new();
    {
        let guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        for &slot in wanted {
            if let Some(nodes) = guard.slot_if_clean(key, slot) {
                resolved.insert(slot.to_owned(), nodes);
            } else {
                dirty.push(slot);
            }
        }
    }
    if dirty.is_empty() {
        return resolved;
    }
    let fresh = extensions::render_slots_with_meta(host, meta, &dirty, cache, key).await;
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    for (slot, nodes) in fresh {
        guard.store_slot(key, &slot, nodes.clone());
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
    (studio, compact, history): (&StudioState, bool, &crate::nav::NavHistory),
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
    if compact || !studio.focused() || !has_content(&main) {
        children.extend(nodes::rail(left, studio, compact));
    }
    children.push(nodes::stage(history, studio, main, bar));
    children.extend(nodes::overlay_stack(layers));
    surface(children)
}

fn surface(children: Vec<UiNode>) -> UiSurface {
    UiSurface {
        id: SURFACE_ID.to_owned(),
        plugin_id: ID.to_owned(),
        service: SERVICE.to_owned(),
        priority: PRIORITY,
        root: nodes::root(children),
    }
}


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
    let compact = key
        .client_context
        .is_some_and(|client| matches!(client.viewport, UiViewport::Compact | UiViewport::Medium));
    Ok(assemble_surface(
        (&studio, compact),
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
    (studio, compact): (&StudioState, bool),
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
    children.push(nodes::stage(studio, main, bar));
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

#[cfg(test)]
mod tests {
    use super::*;
    use nacho_contracts::ui::{CompactPane, NodeStyle};

    fn panes(studio: &StudioState) -> Vec<(NodeStyle, CompactPane)> {
        let slot = || UiNode::Box {
            style: NodeStyle::default(),
            children: vec![UiNode::Divider],
        };
        let overlay = UiNode::Overlay {
            id: "sheet".into(),
            dim_backdrop: true,
            dismiss: None,
            children: vec![UiNode::Divider],
        };
        let surface = assemble_surface(
            (studio, false),
            vec![slot()],
            vec![slot()],
            vec![],
            vec![overlay],
        );
        let UiNode::Box { children, .. } = surface.root else {
            panic!("expected shell layout");
        };
        assert!(matches!(children.last(), Some(UiNode::Overlay { .. })));
        children
            .into_iter()
            .filter_map(|node| match node {
                UiNode::Box { mut style, .. } => {
                    let pane = style.compact_pane.take()?;
                    Some((style, *pane))
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn compact_navigation_names_the_current_destination() {
        for (view, name, icon) in [
            ("chat", "Chat", "message-circle-more"),
            ("settings", "Settings", "settings-2"),
            ("plugins", "Plugins", "puzzle"),
            ("extension", "Content", "panels-top-left"),
        ] {
            let slots = panes(&StudioState {
                active_view: view.into(),
                ..Default::default()
            });
            let identity = |index: usize| {
                let pane = &slots[index].1;
                (pane.label.as_str(), pane.icon.as_str())
            };
            assert_eq!(identity(0), ("Threads", "layers"));
            assert_eq!(identity(1), (name, icon));
        }
    }

    #[test]
    fn compact_metadata_keeps_desktop_slots_and_tracks_navigation() {
        let mut studio = StudioState::default();
        let initial = panes(&studio);
        assert_eq!(initial.len(), 2);
        assert_eq!(initial[0].0.width, Some(252));
        assert!(initial[0].0.resize_width.is_some());
        assert!(initial[0].1.primary_selection.is_none());
        assert!(initial[1].1.primary_selection.is_some());
        studio.selected_session_id = Some("next".into());
        let changed = panes(&studio);
        assert_eq!(initial[1].0.key, changed[1].0.key);
        assert_ne!(
            initial[1].1.primary_selection,
            changed[1].1.primary_selection
        );
        studio.preferences.insert("focus".into(), true.into());
        assert_eq!(panes(&studio).len(), 1);
    }

    #[test]
    fn compact_focus_keeps_the_drawer_and_a_back_route_without_changing_desktop() {
        let mut studio = StudioState {
            sidebar_open: false,
            ..Default::default()
        };
        studio.preferences.insert("focus".into(), true.into());
        let slot = || UiNode::Box {
            style: NodeStyle {
                key: Some("contributor".into()),
                ..Default::default()
            },
            children: vec![UiNode::Divider],
        };
        let surface = assemble_surface((&studio, true), vec![slot()], vec![slot()], vec![], vec![]);
        let UiNode::Box { children, .. } = surface.root else {
            panic!()
        };
        let UiNode::Box { style, .. } = &children[0] else {
            panic!()
        };
        assert_eq!(style.key.as_deref(), Some("shell-rail"));
        let hint = style.compact_pane.as_ref().unwrap();
        assert_eq!(
            hint.placement,
            Some(nacho_contracts::ui::CompactPlacement::Drawer)
        );
        assert!(
            hint.dismiss_on
                .iter()
                .any(|a| a.action_id == "select_session")
        );
        assert_eq!(panes(&studio).len(), 1);
        studio.active_view = "settings".into();
        let back = panes(&studio)[1].1.back.clone().unwrap();
        assert_eq!(back.action_id, "set_view");
        assert_eq!(back.payload["tab"], "__index");
        studio.settings_tab = "__index".into();
        assert_eq!(panes(&studio)[1].1.back.as_ref().unwrap().action_id, "back");
    }
}

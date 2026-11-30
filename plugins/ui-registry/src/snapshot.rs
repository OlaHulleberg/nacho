use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};

use nacho_contracts::services;
use nacho_contracts::ui::{
    LayoutPatch, NodeStyle, RegisterKeybindingsReq, RegisterUiProviderReq, SetLayoutPatchReq,
    SetThemePatchReq, ThemePatch, UiKeybinding, UiNode, UiRenderReq, UiSlot, UiSnapshot, UiSurface,
};
use serde::Deserialize;
use serde_json::Value;

use crate::host::{Host, HostError, call_json, join2};
use crate::store;

pub(crate) const MAX_SLOT_DEPTH: usize = 8;

#[derive(Deserialize)]
struct KernelStatusRes {
    plugins: Vec<PluginStatusEntry>,
}

#[derive(Deserialize)]
struct PluginStatusEntry {
    id: String,
    state: Value,
}

pub(crate) async fn build<H: Host>(
    host: &H,
    include_surfaces: bool,
) -> Result<UiSnapshot, HostError> {
    let (((surfaces, providers), (themes, layouts)), (keybinding_sets, active)) = join2(
        join2(
            join2(
                store::list::<_, UiSurface>(host, store::SURFACES),
                store::list::<_, RegisterUiProviderReq>(host, store::PROVIDERS),
            ),
            join2(
                store::list::<_, SetThemePatchReq>(host, store::THEMES),
                store::list::<_, SetLayoutPatchReq>(host, store::LAYOUTS),
            ),
        ),
        join2(
            store::list::<_, RegisterKeybindingsReq>(host, store::KEYBINDINGS),
            active_plugins(host),
        ),
    )
    .await;
    let mut surfaces = surfaces?;
    let mut providers = providers?;
    let mut themes = themes?;
    let mut layouts = layouts?;
    let mut keybinding_sets = keybinding_sets?;

    if let Some(active) = active? {
        surfaces.retain(|surface| active.contains(&surface.plugin_id));
        providers.retain(|provider| active.contains(&provider.plugin_id));
        themes.retain(|theme| active.contains(&theme.plugin_id));
        layouts.retain(|layout| active.contains(&layout.plugin_id));
        keybinding_sets.retain(|set| active.contains(&set.plugin_id));
    }

    surfaces.sort_by(order_surface);
    providers.sort_by(order_provider);
    themes.sort_by(order_theme);
    layouts.sort_by(order_layout);

    surfaces.extend(render_providers(host, &providers, &surfaces).await);
    surfaces.sort_by(order_surface);

    let root = resolve_root(&surfaces);
    if !include_surfaces && root.is_some() {
        surfaces.clear();
    }

    Ok(UiSnapshot {
        root,
        surfaces,
        theme: merge_themes(&themes),
        layout: merge_layouts(&layouts),
        keybindings: merge_keybindings(keybinding_sets),
    })
}

fn merge_keybindings(sets: Vec<RegisterKeybindingsReq>) -> Vec<UiKeybinding> {
    let mut bindings: Vec<UiKeybinding> = sets.into_iter().flat_map(|set| set.bindings).collect();
    bindings.sort_by(|left, right| {
        right
            .priority
            .cmp(&left.priority)
            .then_with(|| left.chord.cmp(&right.chord))
            .then_with(|| left.id.cmp(&right.id))
    });
    bindings
}

async fn render_providers<H: Host>(
    host: &H,
    providers: &[RegisterUiProviderReq],
    static_surfaces: &[UiSurface],
) -> Vec<UiSurface> {
    let mut rendered = Vec::new();
    let mut window_roots = Vec::new();
    let mut others = Vec::new();
    for provider in providers {
        if provider.slot == UiSlot::WindowRoot {
            window_roots.push(provider);
        } else {
            others.push(provider);
        }
    }
    let mut root_surfaces = Vec::new();
    for provider in window_roots {
        if let Some(surface) = invoke_provider(host, provider).await {
            root_surfaces.push(surface);
        }
    }
    let mut mounted = BTreeSet::new();
    for surface in static_surfaces
        .iter()
        .chain(root_surfaces.iter())
        .filter(|s| s.slot == UiSlot::WindowRoot)
    {
        collect_slot_refs(&surface.root, &mut mounted);
    }
    rendered.extend(root_surfaces);
    if mounted.is_empty() && rendered.is_empty() {
        for provider in others {
            if let Some(surface) = invoke_provider(host, provider).await {
                rendered.push(surface);
            }
        }
        return rendered;
    }
    render_mounted_slots(host, &others, &mut mounted, &mut rendered).await;
    rendered
}

async fn render_mounted_slots<H: Host>(
    host: &H,
    providers: &[&RegisterUiProviderReq],
    mounted: &mut BTreeSet<String>,
    rendered: &mut Vec<UiSurface>,
) {
    let mut done = BTreeSet::new();
    for _ in 0..MAX_SLOT_DEPTH {
        let mut wave = Vec::new();
        for provider in providers {
            if !done.contains(&provider.id) && slot_is_mounted(&provider.slot, mounted) {
                done.insert(provider.id.clone());
                wave.push(*provider);
            }
        }
        if wave.is_empty() {
            break;
        }
        let futures: Vec<_> = wave
            .into_iter()
            .map(|provider| Box::pin(invoke_provider(host, provider)))
            .collect();
        for surface in join_all(futures).await.into_iter().flatten() {
            collect_slot_refs(&surface.root, mounted);
            rendered.push(surface);
        }
    }
}

struct JoinAll<F: Future> {
    futures: Vec<Option<Pin<Box<F>>>>,
    results: Vec<Option<F::Output>>,
}

impl<F: Future> Unpin for JoinAll<F> {}

impl<F: Future> Future for JoinAll<F> {
    type Output = Vec<F::Output>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut pending = false;
        let len = self.futures.len();
        for idx in 0..len {
            if let Some(fut) = self.futures[idx].as_mut() {
                match fut.as_mut().poll(cx) {
                    Poll::Ready(out) => {
                        self.results[idx] = Some(out);
                        self.futures[idx] = None;
                    }
                    Poll::Pending => pending = true,
                }
            }
        }
        if pending {
            return Poll::Pending;
        }
        let out = self
            .results
            .iter_mut()
            .filter_map(Option::take)
            .collect();
        Poll::Ready(out)
    }
}

fn join_all<F: Future>(futures: Vec<Pin<Box<F>>>) -> JoinAll<F> {
    let len = futures.len();
    JoinAll {
        futures: futures.into_iter().map(Some).collect(),
        results: (0..len).map(|_| None).collect(),
    }
}

async fn invoke_provider<H: Host>(
    host: &H,
    provider: &RegisterUiProviderReq,
) -> Option<UiSurface> {
    let request = UiRenderReq {
        slot: Some(provider.slot.clone()),
    };
    call_json(host, &provider.service, "render_ui", &request)
        .await
        .ok()
}

fn slot_is_mounted(slot: &UiSlot, mounted: &BTreeSet<String>) -> bool {
    match slot {
        UiSlot::Named { name } => mounted.contains(name),
        _ => true,
    }
}

fn collect_slot_refs(node: &UiNode, out: &mut BTreeSet<String>) {
    match node {
        UiNode::SlotRef { slot } => {
            out.insert(slot.clone());
        }
        UiNode::Box { children, .. }
        | UiNode::Clickable { children, .. }
        | UiNode::Scroll { children, .. }
        | UiNode::Column { children, .. }
        | UiNode::Row { children, .. }
        | UiNode::Grid { children, .. }
        | UiNode::Card { children, .. }
        | UiNode::Collapsible { children, .. } => {
            for child in children {
                collect_slot_refs(child, out);
            }
        }
        UiNode::Composer {
            bottom_left,
            bottom_right,
            ..
        } => {
            for child in bottom_left.iter().chain(bottom_right.iter()) {
                collect_slot_refs(child, out);
            }
        }
        _ => {}
    }
}

async fn active_plugins<H: Host>(host: &H) -> Result<Option<BTreeSet<String>>, HostError> {
    let Ok(status) = host
        .call(services::KERNEL_CONTROL, "status", Value::Null)
        .await
    else {
        return Ok(None);
    };
    let status: KernelStatusRes = serde_json::from_value(status)
        .map_err(|error| HostError::new("status_decode", error.to_string()))?;
    let active = status
        .plugins
        .into_iter()
        .filter(|entry| entry.state.as_str() == Some("Active"))
        .map(|entry| entry.id)
        .collect();
    Ok(Some(active))
}

fn order_surface(left: &UiSurface, right: &UiSurface) -> Ordering {
    left.priority
        .cmp(&right.priority)
        .then_with(|| left.id.cmp(&right.id))
}

fn order_provider(left: &RegisterUiProviderReq, right: &RegisterUiProviderReq) -> Ordering {
    left.priority
        .cmp(&right.priority)
        .then_with(|| left.id.cmp(&right.id))
}

fn order_theme(left: &SetThemePatchReq, right: &SetThemePatchReq) -> Ordering {
    left.priority
        .cmp(&right.priority)
        .then_with(|| left.plugin_id.cmp(&right.plugin_id))
}

fn order_layout(left: &SetLayoutPatchReq, right: &SetLayoutPatchReq) -> Ordering {
    left.priority
        .cmp(&right.priority)
        .then_with(|| left.plugin_id.cmp(&right.plugin_id))
}

fn resolve_root(surfaces: &[UiSurface]) -> Option<UiNode> {
    let window = surfaces
        .iter()
        .filter(|surface| surface.slot == UiSlot::WindowRoot)
        .max_by(|left, right| order_surface(left, right))?;
    Some(resolve_node(surfaces, &window.root, 0))
}

fn resolve_node(surfaces: &[UiSurface], node: &UiNode, depth: usize) -> UiNode {
    match node {
        UiNode::SlotRef { slot } => resolve_slot(surfaces, slot, depth),
        UiNode::Box { style, children } => UiNode::Box {
            style: style.clone(),
            children: resolve_children(surfaces, children, depth),
        },
        UiNode::Clickable {
            id,
            style,
            active,
            service,
            plugin_id,
            action_id,
            payload,
            children,
            context_menu,
        } => UiNode::Clickable {
            id: id.clone(),
            style: style.clone(),
            active: *active,
            service: service.clone(),
            plugin_id: plugin_id.clone(),
            action_id: action_id.clone(),
            payload: payload.clone(),
            children: resolve_children(surfaces, children, depth),
            context_menu: context_menu.clone(),
        },
        UiNode::Scroll {
            id,
            style,
            children,
        } => UiNode::Scroll {
            id: id.clone(),
            style: style.clone(),
            children: resolve_children(surfaces, children, depth),
        },
        UiNode::Column { gap, children } => UiNode::Column {
            gap: *gap,
            children: resolve_children(surfaces, children, depth),
        },
        UiNode::Row { gap, children } => UiNode::Row {
            gap: *gap,
            children: resolve_children(surfaces, children, depth),
        },
        UiNode::Grid {
            columns,
            gap,
            children,
        } => UiNode::Grid {
            columns: *columns,
            gap: *gap,
            children: resolve_children(surfaces, children, depth),
        },
        other => resolve_composite_node(surfaces, other, depth),
    }
}

fn resolve_composite_node(surfaces: &[UiSurface], node: &UiNode, depth: usize) -> UiNode {
    match node {
        UiNode::Card {
            title,
            tone,
            children,
        } => UiNode::Card {
            title: title.clone(),
            tone: *tone,
            children: resolve_children(surfaces, children, depth),
        },
        UiNode::Collapsible {
            id,
            title,
            subtitle,
            trailing,
            icon,
            tone,
            default_open,
            children,
        } => UiNode::Collapsible {
            id: id.clone(),
            title: title.clone(),
            subtitle: subtitle.clone(),
            trailing: trailing.clone(),
            icon: icon.clone(),
            tone: *tone,
            default_open: *default_open,
            children: resolve_children(surfaces, children, depth),
        },
        UiNode::Composer {
            field_id,
            placeholder,
            service,
            plugin_id,
            action_id,
            supports_attachments,
            attachment_hint,
            bottom_left,
            bottom_right,
        } => UiNode::Composer {
            field_id: field_id.clone(),
            placeholder: placeholder.clone(),
            service: service.clone(),
            plugin_id: plugin_id.clone(),
            action_id: action_id.clone(),
            supports_attachments: *supports_attachments,
            attachment_hint: attachment_hint.clone(),
            bottom_left: resolve_children(surfaces, bottom_left, depth),
            bottom_right: resolve_children(surfaces, bottom_right, depth),
        },
        other => other.clone(),
    }
}

fn resolve_children(surfaces: &[UiSurface], children: &[UiNode], depth: usize) -> Vec<UiNode> {
    let mut out = Vec::with_capacity(children.len());
    for child in children {
        if let UiNode::SlotRef { slot } = child {
            if !matching_surfaces(surfaces, slot).is_empty() {
                out.push(resolve_slot(surfaces, slot, depth));
            }
        } else {
            out.push(resolve_node(surfaces, child, depth));
        }
    }
    out
}

fn resolve_slot(surfaces: &[UiSurface], name: &str, depth: usize) -> UiNode {
    if depth >= MAX_SLOT_DEPTH {
        return empty_box();
    }
    let matching = matching_surfaces(surfaces, name);
    if matching.is_empty() {
        return empty_box();
    }
    if let [surface] = matching.as_slice() {
        return resolve_node(surfaces, &surface.root, depth + 1);
    }
    UiNode::Column {
        gap: 8,
        children: matching
            .iter()
            .map(|surface| resolve_node(surfaces, &surface.root, depth + 1))
            .collect(),
    }
}

fn matching_surfaces<'a>(surfaces: &'a [UiSurface], name: &str) -> Vec<&'a UiSurface> {
    let mut matching: Vec<&UiSurface> = surfaces
        .iter()
        .filter(|surface| matches!(&surface.slot, UiSlot::Named { name: slot } if slot == name))
        .collect();
    matching.sort_by(|left, right| order_surface(left, right));
    matching
}

fn empty_box() -> UiNode {
    UiNode::Box {
        style: NodeStyle::default(),
        children: Vec::new(),
    }
}

fn merge_themes(patches: &[SetThemePatchReq]) -> ThemePatch {
    let mut merged = ThemePatch::default();
    for request in patches {
        overlay_theme(&mut merged, &request.patch);
    }
    merged
}

fn merge_layouts(patches: &[SetLayoutPatchReq]) -> LayoutPatch {
    let mut merged = LayoutPatch::default();
    for request in patches {
        overlay_layout(&mut merged, &request.patch);
    }
    merged
}

fn overlay_theme(target: &mut ThemePatch, patch: &ThemePatch) {
    overlay(&mut target.mode, &patch.mode);
    overlay(&mut target.canvas, &patch.canvas);
    overlay(&mut target.surface, &patch.surface);
    overlay(&mut target.panel, &patch.panel);
    overlay(&mut target.hover, &patch.hover);
    overlay(&mut target.code_bg, &patch.code_bg);
    overlay(&mut target.user_bubble, &patch.user_bubble);
    overlay(&mut target.border, &patch.border);
    overlay(&mut target.text, &patch.text);
    overlay(&mut target.muted, &patch.muted);
    overlay(&mut target.accent, &patch.accent);
    overlay(&mut target.success, &patch.success);
    overlay(&mut target.warning, &patch.warning);
    overlay(&mut target.danger, &patch.danger);
    overlay(&mut target.radius, &patch.radius);
}

fn overlay_layout(target: &mut LayoutPatch, patch: &LayoutPatch) {
    overlay(&mut target.show_sidebar, &patch.show_sidebar);
    overlay(&mut target.show_inspector, &patch.show_inspector);
    overlay(&mut target.show_status_bar, &patch.show_status_bar);
    overlay(&mut target.sidebar_width, &patch.sidebar_width);
    overlay(&mut target.inspector_width, &patch.inspector_width);
    overlay(
        &mut target.replace_main_surface,
        &patch.replace_main_surface,
    );
    overlay(
        &mut target.use_system_titlebar,
        &patch.use_system_titlebar,
    );
}

fn overlay<T: Clone>(target: &mut Option<T>, incoming: &Option<T>) {
    if incoming.is_some() {
        *target = incoming.clone();
    }
}

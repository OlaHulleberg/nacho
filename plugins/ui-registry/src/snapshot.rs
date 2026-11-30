use std::cmp::Ordering;
use std::collections::BTreeSet;

use nacho_contracts::services;
use nacho_contracts::ui::{
    LayoutPatch, RegisterKeybindingsReq, RegisterUiProviderReq, SetLayoutPatchReq,
    SetThemePatchReq, ThemePatch, UiKeybinding, UiNode, UiRenderReq, UiSnapshot, UiSurface,
};
use serde::Deserialize;
use serde_json::Value;

use crate::host::{Host, HostError, call_json, join2};
use crate::store;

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

    surfaces.extend(render_providers(host, &providers, &surfaces, include_surfaces).await);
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
    include_all: bool,
) -> Vec<UiSurface> {
    if include_all {
        let mut rendered = Vec::with_capacity(providers.len());
        for provider in providers {
            if let Some(surface) = invoke_provider(host, provider).await {
                rendered.push(surface);
            }
        }
        return rendered;
    }
    let highest_static = static_surfaces.last();
    for provider in providers.iter().rev() {
        if let Some(best) = highest_static
            && provider.priority < best.priority
        {
            break;
        }
        if let Some(surface) = invoke_provider(host, provider).await {
            return vec![surface];
        }
    }
    Vec::new()
}

async fn invoke_provider<H: Host>(
    host: &H,
    provider: &RegisterUiProviderReq,
) -> Option<UiSurface> {
    call_json(host, &provider.service, "render_ui", &UiRenderReq::default())
        .await
        .ok()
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
    surfaces
        .iter()
        .max_by(|left, right| order_surface(left, right))
        .map(|surface| surface.root.clone())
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
    overlay(&mut target.use_system_titlebar, &patch.use_system_titlebar);
}

fn overlay<T: Clone>(target: &mut Option<T>, incoming: &Option<T>) {
    if incoming.is_some() {
        *target = incoming.clone();
    }
}

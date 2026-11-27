use std::cmp::Ordering;
use std::collections::BTreeSet;

use nacho_contracts::services;
use nacho_contracts::ui::{
    LayoutPatch, SetLayoutPatchReq, SetThemePatchReq, ThemePatch, UiSnapshot, UiSurface,
};
use serde::Deserialize;
use serde_json::Value;

use crate::host::{Host, HostError};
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

pub(crate) async fn build<H: Host>(host: &H) -> Result<UiSnapshot, HostError> {
    let mut surfaces: Vec<UiSurface> = store::list(host, store::SURFACES).await?;
    let mut themes: Vec<SetThemePatchReq> = store::list(host, store::THEMES).await?;
    let mut layouts: Vec<SetLayoutPatchReq> = store::list(host, store::LAYOUTS).await?;

    if let Some(active) = active_plugins(host).await? {
        surfaces.retain(|surface| active.contains(&surface.plugin_id));
        themes.retain(|theme| active.contains(&theme.plugin_id));
        layouts.retain(|layout| active.contains(&layout.plugin_id));
    }

    surfaces.sort_by(order_surface);
    themes.sort_by(order_theme);
    layouts.sort_by(order_layout);

    Ok(UiSnapshot {
        surfaces,
        theme: merge_themes(&themes),
        layout: merge_layouts(&layouts),
    })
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
}

fn overlay<T: Clone>(target: &mut Option<T>, incoming: &Option<T>) {
    if incoming.is_some() {
        *target = incoming.clone();
    }
}
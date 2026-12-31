use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use nacho_contracts::services;
use nacho_contracts::ui::{
    LayoutPatch, RegisterKeybindingsReq, RegisterUiProviderReq, SetLayoutPatchReq,
    SetThemePatchReq, ThemePatch, UiClientContext, UiKeybinding, UiNode, UiRenderReq, UiSnapshot,
    UiSurface,
};
use serde::Deserialize;
use serde_json::Value;

use crate::host::{Host, HostError, call_json, join2};
use crate::store;

#[derive(Deserialize)]
struct KernelStatusRes {
    plugins: Vec<PluginStatusEntry>,
    #[serde(default)]
    active_services: Vec<String>,
}

#[derive(Deserialize)]
struct PluginStatusEntry {
    id: String,
    state: Value,
}

struct ActiveKernel {
    plugins: BTreeSet<String>,
    services: BTreeSet<String>,
}

impl ActiveKernel {
    fn has_provider(&self, provider: &RegisterUiProviderReq) -> bool {
        self.plugins.contains(&provider.plugin_id)
            && (self.services.is_empty() || self.services.contains(&provider.service))
    }
}

#[derive(Clone)]
pub(crate) struct RegistryMeta {
    pub(crate) surfaces: Vec<UiSurface>,
    pub(crate) providers: Vec<RegisterUiProviderReq>,
    pub(crate) theme: ThemePatch,
    pub(crate) layout: LayoutPatch,
    pub(crate) keybindings: Vec<UiKeybinding>,
}

pub(crate) async fn load_meta<H: Host>(host: &H) -> Result<RegistryMeta, HostError> {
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
            active_kernel(host),
        ),
    )
    .await;
    let mut surfaces = surfaces?;
    let mut providers = providers?;
    let mut themes = themes?;
    let mut layouts = layouts?;
    let mut keybinding_sets = keybinding_sets?;

    if let Some(active) = active? {
        surfaces.retain(|surface| active.plugins.contains(&surface.plugin_id));
        providers.retain(|provider| active.has_provider(provider));
        themes.retain(|theme| active.plugins.contains(&theme.plugin_id));
        layouts.retain(|layout| active.plugins.contains(&layout.plugin_id));
        keybinding_sets.retain(|set| active.plugins.contains(&set.plugin_id));
    }

    surfaces.sort_by(order_surface);
    providers.sort_by(order_provider);
    themes.sort_by(order_theme);
    layouts.sort_by(order_layout);

    Ok(RegistryMeta {
        surfaces,
        providers,
        theme: merge_themes(&themes),
        layout: merge_layouts(&layouts),
        keybindings: merge_keybindings(keybinding_sets),
    })
}

pub(crate) async fn build<H: Host>(
    host: &H,
    include_surfaces: bool,
    client_context: Option<UiClientContext>,
) -> Result<UiSnapshot, HostError> {
    build_with_options(host, include_surfaces, client_context, false).await
}

pub(crate) async fn build_with_options<H: Host>(
    host: &H,
    include_surfaces: bool,
    client_context: Option<UiClientContext>,
    bypass_cache: bool,
) -> Result<UiSnapshot, HostError> {
    let meta = load_meta(host).await?;
    let mut cached = BTreeMap::new();
    let req = UiRenderReq {
        client_context,
        bypass_cache,
        ..UiRenderReq::default()
    };
    let rendered = render_providers_incremental(
        host,
        &meta,
        &mut cached,
        None,
        (&req, include_surfaces),
    )
    .await;
    Ok(assemble_snapshot(&meta, rendered, include_surfaces, 0))
}

pub(crate) fn assemble_snapshot(
    meta: &RegistryMeta,
    rendered: Vec<UiSurface>,
    include_surfaces: bool,
    version: u64,
) -> UiSnapshot {
    let mut surfaces = meta.surfaces.clone();
    surfaces.extend(rendered);
    surfaces.sort_by(order_surface);
    let root = if include_surfaces {
        resolve_root(&surfaces)
    } else {
        let top = surfaces.pop().map(|surface| surface.root);
        if top.is_some() {
            surfaces.clear();
        }
        top
    };
    UiSnapshot {
        version,
        root,
        surfaces,
        theme: meta.theme.clone(),
        layout: meta.layout.clone(),
        keybindings: meta.keybindings.clone(),
    }
}

pub(crate) async fn render_providers_incremental<H: Host>(
    host: &H,
    meta: &RegistryMeta,
    cached: &mut BTreeMap<String, UiSurface>,
    dirty_providers: Option<&BTreeSet<String>>,
    opts: (&UiRenderReq, bool),
) -> Vec<UiSurface> {
    let (req, include_all) = opts;
    if include_all {
        let mut rendered = Vec::with_capacity(meta.providers.len());
        for provider in &meta.providers {
            if let Some(surface) =
                render_or_reuse_provider(host, provider, cached, dirty_providers, (req, true)).await
            {
                rendered.push(surface);
            }
        }
        return rendered;
    }
    let highest_static = meta.surfaces.last();
    let cache_surface = meta.providers.len() > 1;
    for provider in meta.providers.iter().rev() {
        if let Some(best) = highest_static
            && provider.priority < best.priority
        {
            break;
        }
        if let Some(surface) =
            render_or_reuse_provider(host, provider, cached, dirty_providers, (req, cache_surface))
                .await
        {
            return vec![surface];
        }
    }
    Vec::new()
}

async fn render_or_reuse_provider<H: Host>(
    host: &H,
    provider: &RegisterUiProviderReq,
    cached: &mut BTreeMap<String, UiSurface>,
    dirty_providers: Option<&BTreeSet<String>>,
    (req, cache_surface): (&UiRenderReq, bool),
) -> Option<UiSurface> {
    let is_dirty = dirty_providers.is_none_or(|set| set.contains(&provider.id));
    if !is_dirty && let Some(surface) = cached.get(&provider.id) {
        return Some(surface.clone());
    }
    if let Some(surface) = invoke_provider(host, provider, req).await {
        if cache_surface {
            cached.insert(provider.id.clone(), surface.clone());
        } else {
            cached.remove(&provider.id);
        }
        return Some(surface);
    }
    cached.remove(&provider.id);
    None
}

async fn invoke_provider<H: Host>(
    host: &H,
    provider: &RegisterUiProviderReq,
    req: &UiRenderReq,
) -> Option<UiSurface> {
    let Ok(body) = serde_json::to_vec(req) else {
        return None;
    };
    match host.call_surface(&provider.service, body).await {
        Ok(surface) => Some(surface),
        Err(error) => {
            if error.code == "deserialize" {
                host.log(
                    "warn",
                    &format!(
                        "ui-registry failed to decode provider '{}' ({}): {}",
                        provider.id, provider.service, error.message
                    ),
                );
            }
            None
        }
    }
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

async fn active_kernel<H: Host>(host: &H) -> Result<Option<ActiveKernel>, HostError> {
    let Ok(status) = call_json::<_, _, KernelStatusRes>(
        host,
        services::KERNEL_CONTROL,
        "status",
        &Value::Null,
    )
    .await
    else {
        return Ok(None);
    };
    let plugins = status
        .plugins
        .into_iter()
        .filter(|entry| entry.state.as_str() == Some("Active"))
        .map(|entry| entry.id)
        .collect();
    let services = status.active_services.into_iter().collect();
    Ok(Some(ActiveKernel { plugins, services }))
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

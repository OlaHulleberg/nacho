use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use nacho_contracts::services;
use nacho_contracts::storage::{KvDeleteReq, KvListReq, KvListRes, KvPutReq};
use nacho_contracts::ui::{UiNode, UiSurface};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_json, call_void, encode};
use crate::state;

pub(crate) const NS_SLOT_PROVIDERS: &str = "ui_shell_slot_providers";
pub(crate) const NS_SLOT_SURFACES: &str = "ui_shell_slot_surfaces";
pub(crate) const NS_VIEWS: &str = "ui_shell_views";
pub(crate) const NS_SETTINGS: &str = "ui_shell_settings";
pub(crate) const NS_DRAWERS: &str = "ui_shell_drawers";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SlotProvider {
    pub id: String,
    pub plugin_id: String,
    pub service: String,
    pub slot: String,
    #[serde(default)]
    pub priority: i32,
    #[serde(default)]
    pub scoped_invalidation: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct SlotSurface {
    pub id: String,
    pub plugin_id: String,
    #[serde(default)]
    pub service: String,
    pub slot: String,
    #[serde(default)]
    pub priority: i32,
    pub root: UiNode,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ViewExtension {
    pub id: String,
    pub plugin_id: String,
    pub title: String,
    #[serde(default)]
    pub subtitle: Option<String>,
    pub icon: String,
    pub slot: String,
    #[serde(default)]
    pub order: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SettingsSectionExtension {
    pub id: String,
    pub plugin_id: String,
    pub label: String,
    pub icon: String,
    pub slot: String,
    #[serde(default)]
    pub order: i32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub replaces: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct DrawerTabExtension {
    pub id: String,
    pub plugin_id: String,
    pub label: String,
    pub icon: String,
    pub slot: String,
    #[serde(default)]
    pub order: i32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct ListExtensionsRes {
    #[serde(default)]
    pub views: Vec<ViewExtension>,
    #[serde(default)]
    pub settings_sections: Vec<SettingsSectionExtension>,
    #[serde(default)]
    pub drawer_tabs: Vec<DrawerTabExtension>,
    #[serde(default)]
    pub slot_providers: Vec<SlotProvider>,
    #[serde(default)]
    pub slot_surfaces: Vec<SlotSurfaceMeta>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SlotSurfaceMeta {
    pub id: String,
    pub plugin_id: String,
    pub slot: String,
    pub priority: i32,
}

#[derive(Debug, Deserialize)]
pub(crate) struct RenderSlotReq {
    pub slot: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct RenderSlotRes {
    pub nodes: Vec<UiNode>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct UnregisterReq {
    pub plugin_id: String,
}

#[derive(Deserialize)]
struct KernelStatusRes {
    plugins: Vec<PluginStatusEntry>,
}

#[derive(Deserialize)]
struct PluginStatusEntry {
    id: String,
    state: Value,
}

pub(crate) async fn put_record<H, T>(
    host: &H,
    namespace: &str,
    key: &str,
    value: &T,
) -> Result<Value, HostError>
where
    H: Host,
    T: Serialize,
{
    let request = KvPutReq {
        namespace: namespace.to_owned(),
        key: key.to_owned(),
        value: encode(value)?,
    };
    call_void(host, services::STORAGE, "kv_put", &request).await?;
    state::emit_updated(host).await?;
    Ok(Value::Null)
}

pub(crate) async fn unregister_plugin<H: Host>(
    host: &H,
    request: UnregisterReq,
) -> Result<Value, HostError> {
    delete_by_plugin::<_, SlotProvider>(host, NS_SLOT_PROVIDERS, &request.plugin_id, |x| {
        (&x.id, &x.plugin_id)
    })
    .await?;
    delete_by_plugin::<_, SlotSurface>(host, NS_SLOT_SURFACES, &request.plugin_id, |x| {
        (&x.id, &x.plugin_id)
    })
    .await?;
    let removed_views =
        delete_by_plugin::<_, ViewExtension>(host, NS_VIEWS, &request.plugin_id, |x| {
            (&x.id, &x.plugin_id)
        })
        .await?;
    delete_by_plugin::<_, SettingsSectionExtension>(host, NS_SETTINGS, &request.plugin_id, |x| {
        (&x.id, &x.plugin_id)
    })
    .await?;
    delete_by_plugin::<_, DrawerTabExtension>(host, NS_DRAWERS, &request.plugin_id, |x| {
        (&x.id, &x.plugin_id)
    })
    .await?;
    if !removed_views.is_empty() {
        state::forget_views(host, &removed_views).await?;
    }
    state::emit_updated(host).await?;
    Ok(Value::Null)
}

pub(crate) async fn list_extensions<H: Host>(host: &H) -> Result<ListExtensionsRes, HostError> {
    let active = active_plugins(host).await;
    let mut views: Vec<ViewExtension> = list_records(host, NS_VIEWS).await?;
    let mut settings: Vec<SettingsSectionExtension> = list_records(host, NS_SETTINGS).await?;
    let mut drawers: Vec<DrawerTabExtension> = list_records(host, NS_DRAWERS).await?;
    let mut providers: Vec<SlotProvider> = list_records(host, NS_SLOT_PROVIDERS).await?;
    let mut surfaces: Vec<SlotSurface> = list_records(host, NS_SLOT_SURFACES).await?;

    if let Some(active) = active {
        views.retain(|x| active.contains(&x.plugin_id));
        settings.retain(|x| active.contains(&x.plugin_id));
        drawers.retain(|x| active.contains(&x.plugin_id));
        providers.retain(|x| active.contains(&x.plugin_id));
        surfaces.retain(|x| active.contains(&x.plugin_id));
    }

    let replaced_settings: BTreeSet<String> = settings
        .iter()
        .flat_map(|section| section.replaces.iter().cloned())
        .collect();
    if !replaced_settings.is_empty() {
        settings.retain(|section| !replaced_settings.contains(&section.id));
    }

    views.sort_by(|a, b| order_ext(a.order, &a.id, b.order, &b.id));
    settings.sort_by(|a, b| order_ext(a.order, &a.id, b.order, &b.id));
    drawers.sort_by(|a, b| order_ext(a.order, &a.id, b.order, &b.id));
    providers.sort_by(|a, b| order_ext(a.priority, &a.id, b.priority, &b.id));
    surfaces.sort_by(|a, b| order_ext(a.priority, &a.id, b.priority, &b.id));

    let slot_surfaces = surfaces
        .into_iter()
        .map(|s| SlotSurfaceMeta {
            id: s.id,
            plugin_id: s.plugin_id,
            slot: s.slot,
            priority: s.priority,
        })
        .collect();

    Ok(ListExtensionsRes {
        views,
        settings_sections: settings,
        drawer_tabs: drawers,
        slot_providers: providers,
        slot_surfaces,
    })
}

#[derive(Debug, Clone, Default)]
pub(crate) struct CachedSlotMeta {
    pub views: Vec<ViewExtension>,
    pub providers: Vec<SlotProvider>,
    pub surfaces: Vec<SlotSurface>,
}

pub(crate) async fn load_slot_meta<H: Host>(host: &H) -> Result<CachedSlotMeta, HostError> {
    let active = active_plugins(host).await;
    let mut views: Vec<ViewExtension> = list_records(host, NS_VIEWS).await?;
    let mut providers: Vec<SlotProvider> = list_records(host, NS_SLOT_PROVIDERS).await?;
    let mut surfaces: Vec<SlotSurface> = list_records(host, NS_SLOT_SURFACES).await?;
    if let Some(active) = active {
        views.retain(|x| active.contains(&x.plugin_id));
        providers.retain(|x| active.contains(&x.plugin_id));
        surfaces.retain(|x| active.contains(&x.plugin_id));
    }
    views.sort_by(|a, b| order_ext(a.order, &a.id, b.order, &b.id));
    providers.sort_by(|a, b| order_ext(a.priority, &a.id, b.priority, &b.id));
    surfaces.sort_by(|a, b| order_ext(a.priority, &a.id, b.priority, &b.id));
    Ok(CachedSlotMeta {
        views,
        providers,
        surfaces,
    })
}

pub(crate) async fn render_slot_with_meta<H: Host>(
    host: &H,
    meta: &CachedSlotMeta,
    slot: &str,
) -> Vec<UiNode> {
    let mut items: BTreeMap<_, _> = meta
        .surfaces
        .iter()
        .filter(|s| s.slot == slot)
        .map(|s| ((s.id.clone(), &s.plugin_id), (s.priority, s.root.clone())))
        .collect();
    for provider in meta.providers.iter().filter(|p| p.slot == slot) {
        if let Some(surface) = invoke_slot_provider(host, provider).await {
            items.insert(
                (surface.id, &provider.plugin_id),
                (surface.priority, surface.root),
            );
        }
    }
    let mut ordered: Vec<_> = items.into_values().collect();
    ordered.sort_by_key(|(priority, _)| *priority);
    ordered.into_iter().map(|(_, node)| node).collect()
}

pub(crate) async fn render_slot<H: Host>(host: &H, slot: &str) -> Result<Vec<UiNode>, HostError> {
    let meta = load_slot_meta(host).await?;
    Ok(render_slot_with_meta(host, &meta, slot).await)
}

async fn invoke_slot_provider<H: Host>(host: &H, provider: &SlotProvider) -> Option<UiSurface> {
    let req = json!({ "slot": provider.slot });
    call_json(host, &provider.service, "render_ui", &req)
        .await
        .ok()
}

fn order_ext(left_ord: i32, left_id: &str, right_ord: i32, right_id: &str) -> Ordering {
    left_ord
        .cmp(&right_ord)
        .then_with(|| left_id.cmp(right_id))
}

async fn active_plugins<H: Host>(host: &H) -> Option<BTreeSet<String>> {
    let status = host
        .call(services::KERNEL_CONTROL, "status", Value::Null)
        .await
        .ok()?;
    let parsed: KernelStatusRes = serde_json::from_value(status).ok()?;
    Some(
        parsed
            .plugins
            .into_iter()
            .filter(|entry| entry.state.as_str() == Some("Active"))
            .map(|entry| entry.id)
            .collect(),
    )
}

async fn list_records<H, T>(host: &H, namespace: &str) -> Result<Vec<T>, HostError>
where
    H: Host,
    T: DeserializeOwned,
{
    let request = KvListReq {
        namespace: namespace.to_owned(),
        prefix: String::new(),
    };
    let response: KvListRes = match call_json(host, services::STORAGE, "kv_list", &request).await {
        Ok(res) => res,
        Err(_) => return Ok(Vec::new()),
    };
    let mut out = Vec::with_capacity(response.entries.len());
    for entry in response.entries {
        if let Ok(item) = serde_json::from_value(entry.value) {
            out.push(item);
        }
    }
    Ok(out)
}

async fn delete_by_plugin<H, T>(
    host: &H,
    namespace: &str,
    plugin_id: &str,
    extract: impl Fn(&T) -> (&str, &str),
) -> Result<Vec<String>, HostError>
where
    H: Host,
    T: DeserializeOwned,
{
    let items: Vec<T> = list_records(host, namespace).await?;
    let mut removed = Vec::new();
    for item in items {
        let (id, owner) = extract(&item);
        if owner == plugin_id {
            let req = KvDeleteReq {
                namespace: namespace.to_owned(),
                key: id.to_owned(),
            };
            call_void(host, services::STORAGE, "kv_delete", &req).await?;
            removed.push(req.key);
        }
    }
    Ok(removed)
}

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use nacho_contracts::protocol::ParallelCall;
use nacho_contracts::services;
use nacho_contracts::storage::{KvDeleteReq, KvGetReq, KvGetRes, KvListReq, KvListRes, KvPutReq};
use nacho_contracts::topics;
use nacho_contracts::ui::{UiClientContext, UiClientRequest, UiNode, UiSurface};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use serde_json::{Value, json};

use crate::cache::{RenderKey, SlotCache};
use crate::host::{Host, HostError, call_json, call_void, encode, join_all, join2};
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
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub metadata: Value,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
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

#[derive(Debug, Serialize, Deserialize)]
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
    fn has_provider(&self, provider: &SlotProvider) -> bool {
        self.plugins.contains(&provider.plugin_id)
            && (self.services.is_empty() || self.services.contains(&provider.service))
    }
}

pub(crate) async fn put_record<H, T>(
    host: &H,
    namespace: &str,
    key: &str,
    value: &T,
) -> Result<bool, HostError>
where
    H: Host,
    T: Serialize,
{
    let encoded = encode(value)?;
    let existing = get_value(host, namespace, key).await?;
    if existing.as_ref() == Some(&encoded) {
        return Ok(false);
    }
    let request = KvPutReq {
        namespace: namespace.to_owned(),
        key: key.to_owned(),
        value: encoded,
    };
    call_void(host, services::STORAGE, "kv_put", &request).await?;
    emit_extensions_updated(host).await?;
    Ok(true)
}

pub(crate) async fn unregister_plugin<H: Host>(
    host: &H,
    request: UnregisterReq,
) -> Result<bool, HostError> {
    let removed_providers =
        delete_by_plugin::<_, SlotProvider>(host, NS_SLOT_PROVIDERS, &request.plugin_id, |x| {
            (&x.id, &x.plugin_id)
        })
        .await?;
    let removed_surfaces =
        delete_by_plugin::<_, SlotSurface>(host, NS_SLOT_SURFACES, &request.plugin_id, |x| {
            (&x.id, &x.plugin_id)
        })
        .await?;
    let removed_views =
        delete_by_plugin::<_, ViewExtension>(host, NS_VIEWS, &request.plugin_id, |x| {
            (&x.id, &x.plugin_id)
        })
        .await?;
    let removed_settings =
        delete_by_plugin::<_, SettingsSectionExtension>(host, NS_SETTINGS, &request.plugin_id, |x| {
            (&x.id, &x.plugin_id)
        })
        .await?;
    let removed_drawers =
        delete_by_plugin::<_, DrawerTabExtension>(host, NS_DRAWERS, &request.plugin_id, |x| {
            (&x.id, &x.plugin_id)
        })
        .await?;
    let changed = !(removed_providers.is_empty()
        && removed_surfaces.is_empty()
        && removed_views.is_empty()
        && removed_settings.is_empty()
        && removed_drawers.is_empty());
    if !removed_views.is_empty() {
        state::forget_views(host, &removed_views).await?;
    }
    if changed {
        emit_extensions_updated(host).await?;
    }
    Ok(changed)
}

async fn emit_extensions_updated<H: Host>(host: &H) -> Result<(), HostError> {
    host.emit(topics::UI_UPDATED, json!({ "kind": "extensions" }))
        .await
}

pub(crate) async fn list_extensions<H: Host>(host: &H) -> Result<ListExtensionsRes, HostError> {
    let (((active, views), (settings, drawers)), (providers, surfaces)) = join2(
        join2(
            join2(
                active_kernel(host),
                list_records::<_, ViewExtension>(host, NS_VIEWS),
            ),
            join2(
                list_records::<_, SettingsSectionExtension>(host, NS_SETTINGS),
                list_records::<_, DrawerTabExtension>(host, NS_DRAWERS),
            ),
        ),
        join2(
            list_records::<_, SlotProvider>(host, NS_SLOT_PROVIDERS),
            list_records::<_, SlotSurface>(host, NS_SLOT_SURFACES),
        ),
    )
    .await;
    let mut views = views?;
    let mut settings = settings?;
    let mut drawers = drawers?;
    let mut providers = providers?;
    let mut surfaces = surfaces?;

    if let Some(active) = active {
        views.retain(|x| active.plugins.contains(&x.plugin_id));
        settings.retain(|x| active.plugins.contains(&x.plugin_id));
        drawers.retain(|x| active.plugins.contains(&x.plugin_id));
        providers.retain(|x| active.has_provider(x));
        surfaces.retain(|x| active.plugins.contains(&x.plugin_id));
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
    let ((active, views), (providers, surfaces)) = join2(
        join2(
            active_kernel(host),
            list_records::<_, ViewExtension>(host, NS_VIEWS),
        ),
        join2(
            list_records::<_, SlotProvider>(host, NS_SLOT_PROVIDERS),
            list_records::<_, SlotSurface>(host, NS_SLOT_SURFACES),
        ),
    )
    .await;
    let mut views = views?;
    let mut providers = providers?;
    let mut surfaces = surfaces?;
    if let Some(active) = active {
        views.retain(|x| active.plugins.contains(&x.plugin_id));
        providers.retain(|x| active.has_provider(x));
        surfaces.retain(|x| active.plugins.contains(&x.plugin_id));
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

type SlotItems = BTreeMap<(String, String), (i32, UiNode)>;

pub(crate) async fn render_slots_with_meta<H: Host>(
    host: &H,
    meta: &CachedSlotMeta,
    slots: &[&str],
    cache: &Mutex<SlotCache>,
    key: RenderKey<'_>,
) -> BTreeMap<String, Vec<UiNode>> {
    if slots.is_empty() {
        return BTreeMap::new();
    }
    let mut items_by_slot: BTreeMap<String, SlotItems> = slots
        .iter()
        .map(|slot| ((*slot).to_owned(), seed_static_surfaces(meta, slot)))
        .collect();
    let targets: Vec<&SlotProvider> = slots
        .iter()
        .flat_map(|slot| meta.providers.iter().filter(move |p| p.slot == *slot))
        .collect();
    let rendered = invoke_slot_providers(host, &targets, key.client_context).await;
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    for (provider, surface) in targets.into_iter().zip(rendered) {
        if let Some(surface) = guard.resolve_provider(key, provider, surface)
            && let Some(items) = items_by_slot.get_mut(&provider.slot)
        {
            items.insert(
                (surface.id, provider.plugin_id.clone()),
                (surface.priority, surface.root),
            );
        }
    }
    drop(guard);
    items_by_slot
        .into_iter()
        .map(|(slot, items)| {
            let mut ordered: Vec<_> = items.into_values().collect();
            ordered.sort_by_key(|(priority, _)| *priority);
            let nodes = ordered.into_iter().map(|(_, node)| node).collect();
            (slot, nodes)
        })
        .collect()
}

fn seed_static_surfaces(meta: &CachedSlotMeta, slot: &str) -> SlotItems {
    meta.surfaces
        .iter()
        .filter(|s| s.slot == slot)
        .map(|s| ((s.id.clone(), s.plugin_id.clone()), (s.priority, s.root.clone())))
        .collect()
}

async fn invoke_slot_providers<H: Host>(
    host: &H,
    providers: &[&SlotProvider],
    client_context: Option<&UiClientContext>,
) -> Vec<Result<Option<UiSurface>, ()>> {
    if providers.is_empty() {
        return Vec::new();
    }
    if let [provider] = providers {
        let req = UiClientRequest {
            request: RenderSlotReq {
                slot: provider.slot.clone(),
            },
            client_context: client_context.cloned(),
        };
        return vec![invoke_single_provider(host, provider, &req).await];
    }
    if host.prefers_native_surfaces() {
        return invoke_slot_providers_native(host, providers, client_context).await;
    }
    let calls: Vec<ParallelCall> = providers
        .iter()
        .map(|provider| ParallelCall {
            service: provider.service.clone(),
            method: "render_ui".to_owned(),
            input: json!(UiClientRequest {
                request: RenderSlotReq {
                    slot: provider.slot.clone()
                },
                client_context: client_context.cloned(),
            }),
        })
        .collect();
    let batch = call_json::<_, _, Vec<Result<Box<RawValue>, String>>>(
        host,
        services::KERNEL_CONTROL,
        "call_parallel",
        &calls,
    )
    .await;
    match batch {
        Ok(results) if results.len() == providers.len() => providers
            .iter()
            .zip(results)
            .map(|(provider, res)| decode_slot_surface(host, provider, res))
            .collect(),
        Err(error) if matches!(error.code.as_str(), "unknown_method" | "service_not_found") => {
            invoke_slot_providers_sequential(host, providers, &calls).await
        }
        _ => vec![Err(()); providers.len()],
    }
}

fn decode_slot_surface<H: Host>(
    host: &H,
    provider: &SlotProvider,
    result: Result<Box<RawValue>, String>,
) -> Result<Option<UiSurface>, ()> {
    let raw = match result {
        Ok(raw) => raw,
        Err(error) if is_absent_provider_error(&error) => return Ok(None),
        Err(_) => return Err(()),
    };
    serde_json::from_str(raw.get()).map_err(|error| {
        host.log(
            "warn",
            &format!(
                "ui-shell failed to decode slot '{}' from plugin '{}': {error}",
                provider.slot, provider.plugin_id
            ),
        );
    })
}

fn is_absent_provider_error(error: &str) -> bool {
    error.contains("[unknown_method]") || error.contains("not found")
}

async fn invoke_slot_providers_sequential<H: Host>(
    host: &H,
    providers: &[&SlotProvider],
    calls: &[ParallelCall],
) -> Vec<Result<Option<UiSurface>, ()>> {
    let mut out = Vec::with_capacity(providers.len());
    for (provider, call) in providers.iter().zip(calls) {
        let result = call_json(host, &call.service, &call.method, &call.input).await;
        let mapped = match result {
            Ok(surface) => Ok(surface),
            Err(error) if matches!(error.code.as_str(), "unknown_method" | "service_not_found") => {
                Ok(None)
            }
            Err(error) => {
                if error.code == "deserialize" {
                    host.log(
                        "warn",
                        &format!(
                            "ui-shell failed to decode slot '{}' from plugin '{}': {}",
                            provider.slot, provider.plugin_id, error.message
                        ),
                    );
                }
                Err(())
            }
        };
        out.push(mapped);
    }
    out
}

fn order_ext(left_ord: i32, left_id: &str, right_ord: i32, right_id: &str) -> Ordering {
    left_ord
        .cmp(&right_ord)
        .then_with(|| left_id.cmp(right_id))
}

async fn active_kernel<H: Host>(host: &H) -> Option<ActiveKernel> {
    let parsed: KernelStatusRes =
        call_json(host, services::KERNEL_CONTROL, "status", &Value::Null)
            .await
            .ok()?;
    let plugins = parsed
        .plugins
        .into_iter()
        .filter(|entry| entry.state.as_str() == Some("Active"))
        .map(|entry| entry.id)
        .collect();
    let services = parsed.active_services.into_iter().collect();
    Some(ActiveKernel { plugins, services })
}

async fn get_value<H: Host>(
    host: &H,
    namespace: &str,
    key: &str,
) -> Result<Option<Value>, HostError> {
    let request = KvGetReq {
        namespace: namespace.to_owned(),
        key: key.to_owned(),
    };
    let response: KvGetRes = call_json(host, services::STORAGE, "kv_get", &request).await?;
    Ok(response.value)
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


async fn invoke_single_provider<H: Host>(
    host: &H,
    provider: &SlotProvider,
    req: &UiClientRequest<RenderSlotReq>,
) -> Result<Option<UiSurface>, ()> {
    let Ok(body) = serde_json::to_vec(req) else {
        return Err(());
    };
    match host.call_surface(&provider.service, body).await {
        Ok(surface) => Ok(surface),
        Err(error) if matches!(error.code.as_str(), "unknown_method" | "service_not_found") => {
            Ok(None)
        }
        Err(error) => {
            if error.code == "deserialize" {
                host.log(
                    "warn",
                    &format!(
                        "ui-shell failed to decode slot '{}' from plugin '{}': {}",
                        provider.slot, provider.plugin_id, error.message
                    ),
                );
            }
            Err(())
        }
    }
}

async fn invoke_slot_providers_native<H: Host>(
    host: &H,
    providers: &[&SlotProvider],
    client_context: Option<&UiClientContext>,
) -> Vec<Result<Option<UiSurface>, ()>> {
    let futs = providers
        .iter()
        .map(|&provider| {
            let req = UiClientRequest {
                request: RenderSlotReq {
                    slot: provider.slot.clone(),
                },
                client_context: client_context.cloned(),
            };
            Box::pin(async move { invoke_single_provider(host, provider, &req).await })
                as crate::host::HostFuture<'_, Result<Option<UiSurface>, ()>>
        })
        .collect();
    join_all(futs).await
}

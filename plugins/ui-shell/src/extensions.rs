use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use nacho_contracts::protocol::ParallelCall;
use nacho_contracts::services;
use nacho_contracts::storage::{KvDeleteReq, KvListReq, KvListRes, KvPutReq};
use nacho_contracts::topics;
use nacho_contracts::ui::{UiClientContext, UiClientRequest, UiNode, UiSurface};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use serde_json::{Value, json};

use crate::cache::{RenderKey, SlotCache};
use crate::host::{Host, HostError, call_json, call_void, encode, join2};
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
    emit_extensions_updated(host).await?;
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
    emit_extensions_updated(host).await?;
    Ok(Value::Null)
}

async fn emit_extensions_updated<H: Host>(host: &H) -> Result<(), HostError> {
    host.emit(topics::UI_UPDATED, json!({ "kind": "extensions" }))
        .await
}

pub(crate) async fn list_extensions<H: Host>(host: &H) -> Result<ListExtensionsRes, HostError> {
    let (((active, views), (settings, drawers)), (providers, surfaces)) = join2(
        join2(
            join2(
                active_plugins(host),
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
    let ((active, views), (providers, surfaces)) = join2(
        join2(
            active_plugins(host),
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
    let raw = result.map_err(|_| ())?;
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

async fn invoke_slot_providers_sequential<H: Host>(
    host: &H,
    providers: &[&SlotProvider],
    calls: &[ParallelCall],
) -> Vec<Result<Option<UiSurface>, ()>> {
    let mut out = Vec::with_capacity(providers.len());
    for (provider, call) in providers.iter().zip(calls) {
        let result = call_json(host, &call.service, &call.method, &call.input).await;
        out.push(result.map_err(|error| {
            if error.code == "deserialize" {
                host.log(
                    "warn",
                    &format!(
                        "ui-shell failed to decode slot '{}' from plugin '{}': {}",
                        provider.slot, provider.plugin_id, error.message
                    ),
                );
            }
        }));
    }
    out
}

fn order_ext(left_ord: i32, left_id: &str, right_ord: i32, right_id: &str) -> Ordering {
    left_ord
        .cmp(&right_ord)
        .then_with(|| left_id.cmp(right_id))
}

async fn active_plugins<H: Host>(host: &H) -> Option<BTreeSet<String>> {
    let parsed: KernelStatusRes =
        call_json(host, services::KERNEL_CONTROL, "status", &Value::Null)
            .await
            .ok()?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::HostFuture;

    #[derive(Default)]
    struct LogHost {
        logs: Mutex<Vec<(String, String)>>,
    }

    impl Host for LogHost {
        fn call<'a>(
            &'a self,
            _service: &'a str,
            _method: &'a str,
            _input: Value,
        ) -> HostFuture<'a, Result<Value, HostError>> {
            Box::pin(async { Err(HostError::new("unsupported", "unused")) })
        }

        fn emit<'a>(
            &'a self,
            _topic: &'a str,
            _data: Value,
        ) -> HostFuture<'a, Result<(), HostError>> {
            Box::pin(async { Ok(()) })
        }

        fn log(&self, level: &str, message: &str) {
            self.logs
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push((level.to_owned(), message.to_owned()));
        }
    }

    fn slot_provider() -> SlotProvider {
        SlotProvider {
            id: "nacho.ui.sidebar.left-rail".into(),
            plugin_id: "nacho.ui.sidebar".into(),
            service: "service.ui.sidebar".into(),
            slot: "left_rail".into(),
            priority: 100,
            scoped_invalidation: true,
            metadata: Value::Null,
        }
    }

    #[test]
    fn decode_slot_surface_preserves_unknown_preview_and_logs_malformed_json() {
        let host = LogHost::default();
        let provider = slot_provider();
        let future_surface = json!({
            "id": "nacho.ui.sidebar.left-rail",
            "plugin_id": "nacho.ui.sidebar",
            "service": "service.ui.sidebar",
            "priority": 100,
            "root": {
                "type": "box",
                "style": {
                    "key": "sidebar-expanded",
                    "action_preview": { "kind": "future_kind", "value": 7 }
                },
                "children": []
            }
        });
        let raw = RawValue::from_string(future_surface.to_string()).unwrap();
        let decoded = decode_slot_surface(&host, &provider, Ok(raw))
            .unwrap()
            .unwrap();
        let encoded = serde_json::to_value(&decoded).unwrap();
        assert_eq!(
            encoded["root"]["style"]["action_preview"],
            json!({ "kind": "future_kind", "value": 7 })
        );
        assert!(host.logs.lock().unwrap().is_empty());

        let broken = RawValue::from_string(r#"{"id": 42}"#.into()).unwrap();
        assert!(decode_slot_surface(&host, &provider, Ok(broken)).is_err());
        let logs = host.logs.lock().unwrap();
        assert_eq!(logs.len(), 1);
        assert_eq!(logs[0].0, "warn");
        assert!(logs[0].1.contains("left_rail"));
        assert!(logs[0].1.contains("nacho.ui.sidebar"));
    }
}

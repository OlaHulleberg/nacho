use std::collections::BTreeMap;

use nacho_contracts::services;
use nacho_contracts::storage::{KvGetReq, KvGetRes, KvPutReq};
use nacho_contracts::tools::InvokeToolRes;
use nacho_contracts::ui::{
    LayoutPatch, SetLayoutPatchReq, SetThemePatchReq, ThemePatch, UiNode, UiSlot, UiSnapshot,
    UiSurface,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_json, call_void, decode, encode};
use crate::manifest::{ID, SERVICE};
use crate::tools_plugin::ok_res;

const NAMESPACE: &str = "devtools";
const OVERRIDES_KEY: &str = "ui_overrides";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct StoredOverrides {
    theme: Option<SetThemePatchReq>,
    layout: Option<SetLayoutPatchReq>,
    surfaces: BTreeMap<String, UiSurface>,
}

pub(crate) async fn restore_overrides<H: Host>(host: &H) {
    let overrides = load_overrides(host).await;
    apply_overrides(host, &overrides).await;
}

pub(crate) async fn reset_overrides<H: Host>(host: &H) -> Result<Value, HostError> {
    save_overrides(host, &StoredOverrides::default()).await?;
    let _ = host
        .call(services::UI, "unregister_plugin", json!({ "plugin_id": ID }))
        .await;
    Ok(json!({ "reset": true }))
}

pub(crate) async fn ui_inspect<H: Host>(host: &H) -> Result<InvokeToolRes, HostError> {
    let snap: UiSnapshot = call_json(
        host,
        services::UI,
        "get_snapshot",
        &json!({ "include_surfaces": true }),
    )
    .await?;
    let surfaces: Vec<Value> = snap
        .surfaces
        .iter()
        .map(|s| {
            json!({
                "id": s.id,
                "plugin_id": s.plugin_id,
                "service": s.service,
                "slot": s.slot,
                "priority": s.priority
            })
        })
        .collect();
    let count = surfaces.len();
    Ok(ok_res(
        format!("Inspected {count} UI surfaces"),
        json!({
            "theme": snap.theme,
            "layout": snap.layout,
            "surfaces": surfaces,
            "additive_slots": [
                "sidebar_top",
                "sidebar_footer",
                "header_extra",
                "composer_top",
                "status_bar"
            ]
        }),
    ))
}

#[derive(Debug, Deserialize)]
struct SetThemeArgs {
    #[serde(default = "default_override_priority")]
    priority: i32,
    #[serde(flatten)]
    patch: ThemePatch,
}

fn default_override_priority() -> i32 {
    60
}

pub(crate) async fn ui_set_theme<H: Host>(
    host: &H,
    arguments: Value,
) -> Result<InvokeToolRes, HostError> {
    let args: SetThemeArgs = decode(arguments)?;
    let req = SetThemePatchReq {
        plugin_id: ID.to_owned(),
        priority: args.priority,
        patch: args.patch,
    };
    let mut overrides = load_overrides(host).await;
    overrides.theme = Some(req.clone());
    save_overrides(host, &overrides).await?;
    call_void(host, services::UI, "set_theme_patch", &req).await?;
    Ok(ok_res(
        "Applied live theme patch".to_owned(),
        encode(&req)?,
    ))
}

#[derive(Debug, Deserialize)]
struct SetLayoutArgs {
    #[serde(default = "default_override_priority")]
    priority: i32,
    #[serde(flatten)]
    patch: LayoutPatch,
}

pub(crate) async fn ui_set_layout<H: Host>(
    host: &H,
    arguments: Value,
) -> Result<InvokeToolRes, HostError> {
    let args: SetLayoutArgs = decode(arguments)?;
    let req = SetLayoutPatchReq {
        plugin_id: ID.to_owned(),
        priority: args.priority,
        patch: args.patch,
    };
    let mut overrides = load_overrides(host).await;
    overrides.layout = Some(req.clone());
    save_overrides(host, &overrides).await?;
    call_void(host, services::UI, "set_layout_patch", &req).await?;
    Ok(ok_res(
        "Applied live layout patch".to_owned(),
        encode(&req)?,
    ))
}

#[derive(Debug, Deserialize)]
struct RegisterSurfaceArgs {
    surface_id: String,
    slot: String,
    #[serde(default = "default_surface_priority")]
    priority: i32,
    root: UiNode,
}

fn default_surface_priority() -> i32 {
    20
}

pub(crate) async fn ui_register_surface<H: Host>(
    host: &H,
    arguments: Value,
) -> Result<InvokeToolRes, HostError> {
    let args: RegisterSurfaceArgs = decode(arguments)?;
    let slot = parse_slot(&args.slot);
    let surface = UiSurface {
        id: args.surface_id.clone(),
        plugin_id: ID.to_owned(),
        service: SERVICE.to_owned(),
        slot,
        priority: args.priority,
        root: args.root,
    };
    let mut overrides = load_overrides(host).await;
    overrides.surfaces.insert(args.surface_id.clone(), surface.clone());
    save_overrides(host, &overrides).await?;
    call_void(host, services::UI, "register_surface", &surface).await?;
    Ok(ok_res(
        format!("Registered live UI surface {}", args.surface_id),
        json!({ "surface_id": args.surface_id, "slot": args.slot }),
    ))
}

#[derive(Debug, Deserialize)]
struct RemoveSurfaceArgs {
    surface_id: String,
}

pub(crate) async fn ui_remove_surface<H: Host>(
    host: &H,
    arguments: Value,
) -> Result<InvokeToolRes, HostError> {
    let args: RemoveSurfaceArgs = decode(arguments)?;
    let mut overrides = load_overrides(host).await;
    let removed = overrides.surfaces.remove(&args.surface_id).is_some();
    save_overrides(host, &overrides).await?;
    let _ = host
        .call(services::UI, "unregister_plugin", json!({ "plugin_id": ID }))
        .await;
    apply_overrides(host, &overrides).await;
    Ok(ok_res(
        format!("Removed live UI surface {}", args.surface_id),
        json!({ "surface_id": args.surface_id, "removed": removed }),
    ))
}

fn parse_slot(name: &str) -> UiSlot {
    if name.eq_ignore_ascii_case("window_root") {
        UiSlot::WindowRoot
    } else {
        UiSlot::Named {
            name: name.trim().to_owned(),
        }
    }
}

async fn apply_overrides<H: Host>(host: &H, overrides: &StoredOverrides) {
    if let Some(theme) = &overrides.theme {
        let _ = call_void(host, services::UI, "set_theme_patch", theme).await;
    }
    if let Some(layout) = &overrides.layout {
        let _ = call_void(host, services::UI, "set_layout_patch", layout).await;
    }
    for surface in overrides.surfaces.values() {
        let _ = call_void(host, services::UI, "register_surface", surface).await;
    }
}

async fn load_overrides<H: Host>(host: &H) -> StoredOverrides {
    let req = KvGetReq {
        namespace: NAMESPACE.to_owned(),
        key: OVERRIDES_KEY.to_owned(),
    };
    call_json::<_, _, KvGetRes>(host, services::STORAGE, "kv_get", &req)
        .await
        .ok()
        .and_then(|res| res.value)
        .and_then(|val| serde_json::from_value(val).ok())
        .unwrap_or_default()
}

async fn save_overrides<H: Host>(
    host: &H,
    overrides: &StoredOverrides,
) -> Result<(), HostError> {
    let req = KvPutReq {
        namespace: NAMESPACE.to_owned(),
        key: OVERRIDES_KEY.to_owned(),
        value: encode(overrides)?,
    };
    call_void(host, services::STORAGE, "kv_put", &req).await
}

use std::collections::BTreeMap;

use nacho_contracts::services;
use nacho_contracts::storage::{KvGetReq, KvGetRes, KvPutReq};
use nacho_contracts::tools::InvokeToolRes;
use nacho_contracts::ui::{
    LayoutPatch, SetLayoutPatchReq, SetThemePatchReq, ThemePatch, UiNode, UiSnapshot, UiSurface,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_json, call_void, decode, encode};
use crate::manifest::{ID, SERVICE};
use crate::tools_plugin::ok_res;

const NAMESPACE: &str = "devtools";
const OVERRIDES_KEY: &str = "ui_overrides";
const UI_SHELL_SERVICE: &str = "service.ui.shell";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredSurface {
    slot: String,
    surface: UiSurface,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct StoredOverrides {
    theme: Option<SetThemePatchReq>,
    layout: Option<SetLayoutPatchReq>,
    surfaces: BTreeMap<String, StoredSurface>,
}

pub(crate) async fn restore_overrides<H: Host>(host: &H) {
    let overrides = load_overrides(host).await;
    apply_overrides(host, &overrides).await;
}

pub(crate) async fn reset_overrides<H: Host>(host: &H) -> Result<Value, HostError> {
    save_overrides(host, &StoredOverrides::default()).await?;
    unregister_all(host).await;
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
                "priority": s.priority
            })
        })
        .collect();
    let shell_extensions = host
        .call(UI_SHELL_SERVICE, "list_extensions", Value::Null)
        .await
        .ok();
    let count = surfaces.len();
    Ok(ok_res(
        format!("Inspected {count} root UI surfaces"),
        json!({
            "theme": snap.theme,
            "layout": snap.layout,
            "surfaces": surfaces,
            "shell_extensions": shell_extensions,
            "shell_slots": [
                "left_rail",
                "center_stage",
                "right_drawer",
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
    let slot = args.slot.trim().to_owned();
    let surface = UiSurface {
        id: args.surface_id.clone(),
        plugin_id: ID.to_owned(),
        service: SERVICE.to_owned(),
        priority: args.priority,
        root: args.root,
    };
    let stored = StoredSurface {
        slot: slot.clone(),
        surface,
    };
    let mut overrides = load_overrides(host).await;
    overrides
        .surfaces
        .insert(args.surface_id.clone(), stored.clone());
    save_overrides(host, &overrides).await?;
    register_stored_surface(host, &stored).await?;
    Ok(ok_res(
        format!("Registered live UI surface {}", args.surface_id),
        json!({ "surface_id": args.surface_id, "slot": slot }),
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
    unregister_all(host).await;
    apply_overrides(host, &overrides).await;
    Ok(ok_res(
        format!("Removed live UI surface {}", args.surface_id),
        json!({ "surface_id": args.surface_id, "removed": removed }),
    ))
}

async fn unregister_all<H: Host>(host: &H) {
    let payload = json!({ "plugin_id": ID });
    let _ = host
        .call(services::UI, "unregister_plugin", payload.clone())
        .await;
    let _ = host
        .call(UI_SHELL_SERVICE, "unregister_plugin", payload)
        .await;
}

async fn register_stored_surface<H: Host>(
    host: &H,
    stored: &StoredSurface,
) -> Result<(), HostError> {
    if stored.slot.is_empty() || stored.slot.eq_ignore_ascii_case("window_root") {
        return call_void(host, services::UI, "register_surface", &stored.surface).await;
    }
    let req = json!({
        "id": stored.surface.id,
        "plugin_id": stored.surface.plugin_id,
        "service": stored.surface.service,
        "slot": stored.slot,
        "priority": stored.surface.priority,
        "root": stored.surface.root,
    });
    call_void(host, UI_SHELL_SERVICE, "register_slot_surface", &req).await
}

async fn apply_overrides<H: Host>(host: &H, overrides: &StoredOverrides) {
    if let Some(theme) = &overrides.theme {
        let _ = call_void(host, services::UI, "set_theme_patch", theme).await;
    }
    if let Some(layout) = &overrides.layout {
        let _ = call_void(host, services::UI, "set_layout_patch", layout).await;
    }
    for stored in overrides.surfaces.values() {
        let _ = register_stored_surface(host, stored).await;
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

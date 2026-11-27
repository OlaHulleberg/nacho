use nacho_contracts::runtime::{RegisterRuntimeReq, UnregisterRuntimeReq};
use nacho_contracts::services;
use nacho_contracts::tools::RegisterToolReq;
use nacho_contracts::ui::{SetThemePatchReq, ThemePatch};
use serde_json::json;

use crate::catalog::{self, CatalogItem, CatalogKind};
use crate::host::{Host, HostError, call_void};
use crate::manifest::{ID, THEME_PRIORITY};
use crate::store;

pub(crate) async fn apply<H: Host>(host: &H, item: &CatalogItem) -> Result<(), HostError> {
    match item.kind {
        CatalogKind::ThemePatch => apply_theme(host, item).await,
        CatalogKind::Tool => register_tool(host, item).await,
        CatalogKind::Runtime => register_runtime(host, item).await,
        CatalogKind::Banner => Ok(()),
    }
}

pub(crate) async fn reverse<H: Host>(host: &H, item: &CatalogItem) -> Result<(), HostError> {
    match item.kind {
        CatalogKind::ThemePatch => set_patch(host, ThemePatch::default()).await,
        CatalogKind::Tool => unregister_tool(host, item).await,
        CatalogKind::Runtime => unregister_runtime(host, item).await,
        CatalogKind::Banner => Ok(()),
    }
}

pub(crate) async fn restore<H: Host>(host: &H) -> Result<(), HostError> {
    let installed = store::catalog_list(host).await?;
    for record in installed {
        if let Some(item) = catalog::find(&record.id) {
            let _ = apply(host, item).await;
        }
    }
    Ok(())
}

async fn apply_theme<H: Host>(host: &H, item: &CatalogItem) -> Result<(), HostError> {
    remove_other_themes(host, &item.id).await?;
    let patch = catalog::theme_patch(&item.id)
        .ok_or_else(|| HostError::new("invalid_catalog", "missing theme patch"))?;
    set_patch(host, patch).await
}

async fn remove_other_themes<H: Host>(host: &H, keep: &str) -> Result<(), HostError> {
    let installed = store::catalog_list(host).await?;
    let mut cleared = false;
    for record in installed {
        if record.id == keep {
            continue;
        }
        let Some(other) = catalog::find(&record.id) else {
            continue;
        };
        if other.kind == CatalogKind::ThemePatch {
            store::catalog_delete(host, &record.id).await?;
            cleared = true;
        }
    }
    if cleared {
        set_patch(host, ThemePatch::default()).await?;
    }
    Ok(())
}

async fn set_patch<H: Host>(host: &H, patch: ThemePatch) -> Result<(), HostError> {
    let request = SetThemePatchReq {
        plugin_id: ID.to_owned(),
        priority: THEME_PRIORITY,
        patch,
    };
    call_void(host, services::UI, "set_theme_patch", &request).await
}

async fn register_tool<H: Host>(host: &H, item: &CatalogItem) -> Result<(), HostError> {
    let def = catalog::tool_def(&item.id)
        .ok_or_else(|| HostError::new("invalid_catalog", "missing tool definition"))?;
    let request = RegisterToolReq {
        plugin_id: ID.to_owned(),
        service: services::MARKETPLACE.to_owned(),
        def,
    };
    call_void(host, services::TOOLS, "register_tool", &request).await
}

async fn unregister_tool<H: Host>(host: &H, item: &CatalogItem) -> Result<(), HostError> {
    if catalog::tool_def(&item.id).is_none() {
        return Err(HostError::new("invalid_catalog", "missing tool definition"));
    }
    let request = json!({ "plugin_id": ID });
    let _ = host
        .call(services::TOOLS, "unregister_plugin", request)
        .await?;
    let installed = store::catalog_list(host).await?;
    for record in installed {
        if record.id == item.id {
            continue;
        }
        if let Some(other) = catalog::find(&record.id)
            && other.kind == CatalogKind::Tool
        {
            register_tool(host, other).await?;
        }
    }
    Ok(())
}

async fn register_runtime<H: Host>(host: &H, item: &CatalogItem) -> Result<(), HostError> {
    let target = catalog::runtime_target(&item.id)
        .ok_or_else(|| HostError::new("invalid_catalog", "missing runtime target"))?;
    let request = RegisterRuntimeReq { target };
    call_void(host, services::RUNTIMES, "register", &request).await
}

async fn unregister_runtime<H: Host>(host: &H, item: &CatalogItem) -> Result<(), HostError> {
    let target = catalog::runtime_target(&item.id)
        .ok_or_else(|| HostError::new("invalid_catalog", "missing runtime target"))?;
    let request = UnregisterRuntimeReq { id: target.id };
    call_void(host, services::RUNTIMES, "unregister", &request).await
}

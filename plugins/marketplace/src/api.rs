use std::collections::BTreeMap;

use nacho_contracts::marketplace::{
    InstallReq, InstalledListRes, InstalledRecord, PluginPackage, PublishReq, RemoveReq, SearchReq,
    SearchRes, SelfUpdateReq,
};
use nacho_contracts::protocol::{PluginLoadReq, PluginReloadReq, PluginUnloadReq};
use nacho_contracts::services;
use nacho_contracts::ui::{UiActionReq, UiActionRes};
use serde_json::{Value, json};

use crate::checksum::encode_base64;
use crate::host::{Host, HostError, call_json, decode, encode};
use crate::manifest::{ID, VERSION};
use crate::registry;
use crate::store;
use crate::surface;

pub(crate) async fn dispatch<H: Host>(
    host: &H,
    service: &str,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    if service != services::MARKETPLACE {
        return Err(unknown(service, method));
    }
    match method {
        "version" => Ok(json!({ "version": VERSION })),
        "search" => search(host, decode(input)?).await,
        "list_installed" => list_installed(host).await,
        "install" => install(host, decode(input)?).await,
        "remove" => remove(host, decode(input)?).await,
        "publish" => publish(host, decode(input)?).await,
        "self_update" => self_update(host, decode(input)?).await,
        "ui_action" => ui_action(host, decode(input)?).await,
        _ => Err(unknown(service, method)),
    }
}

async fn search<H: Host>(host: &H, request: SearchReq) -> Result<Value, HostError> {
    let registry_url = request
        .registry_url
        .ok_or_else(|| HostError::new("missing_registry", "search requires registry_url"))?;
    let index = registry::fetch_index(host, &registry_url).await?;
    let query = request.query.to_lowercase();
    let packages: Vec<PluginPackage> = index
        .packages
        .into_iter()
        .filter(|package| matches_query(package, &query))
        .collect();
    encode(&SearchRes { packages })
}

fn matches_query(package: &PluginPackage, query: &str) -> bool {
    query.is_empty()
        || package.id.to_lowercase().contains(query)
        || package.description.to_lowercase().contains(query)
}

async fn list_installed<H: Host>(host: &H) -> Result<Value, HostError> {
    let installed = store::list(host).await?;
    encode(&InstalledListRes { installed })
}

async fn install<H: Host>(host: &H, request: InstallReq) -> Result<Value, HostError> {
    let package = resolve_package(host, &request).await?;
    let bytes = registry::download_verified(host, &package).await?;
    let existing = store::get(host, &package.id).await?.is_some();
    install_wasm(host, &package.id, &bytes, existing).await?;
    let record = InstalledRecord {
        id: package.id.clone(),
        version: package.version.clone(),
        sha256: package.sha256.to_ascii_lowercase(),
        source_url: package.download_url.clone(),
    };
    store::put(host, &record).await?;
    let _ = surface::refresh(host).await;
    encode(&record)
}

async fn resolve_package<H: Host>(
    host: &H,
    request: &InstallReq,
) -> Result<PluginPackage, HostError> {
    if let Some(package) = request.package.clone() {
        return Ok(package);
    }
    let registry_url = request
        .registry_url
        .clone()
        .ok_or_else(|| HostError::new("missing_registry", "install requires registry_url"))?;
    registry::find_package(host, &registry_url, &request.id).await
}

async fn install_wasm<H: Host>(
    host: &H,
    id: &str,
    bytes: &[u8],
    existing: bool,
) -> Result<(), HostError> {
    let wasm_base64 = encode_base64(bytes);
    if existing {
        let request = PluginReloadReq {
            plugin_id: id.to_owned(),
            wasm_base64,
        };
        let _: Value = call_json(host, services::KERNEL_CONTROL, "reload_plugin", &request).await?;
    } else {
        let request = PluginLoadReq { wasm_base64 };
        let _: Value = call_json(host, services::KERNEL_CONTROL, "load_plugin", &request).await?;
    }
    Ok(())
}

async fn remove<H: Host>(host: &H, request: RemoveReq) -> Result<Value, HostError> {
    let unload = PluginUnloadReq {
        plugin_id: request.id.clone(),
    };
    let _: Value = call_json(host, services::KERNEL_CONTROL, "unload_plugin", &unload).await?;
    store::delete(host, &request.id).await?;
    let _ = surface::refresh(host).await;
    Ok(Value::Null)
}

async fn publish<H: Host>(host: &H, request: PublishReq) -> Result<Value, HostError> {
    let mut headers = BTreeMap::new();
    headers.insert("content-type".to_owned(), "application/json".to_owned());
    if let Some(token) = request.token {
        headers.insert("authorization".to_owned(), format!("Bearer {token}"));
    }
    let body = serde_json::to_string(&request.package)
        .map_err(|error| HostError::new("serialize", error.to_string()))?;
    let response =
        registry::request(host, "POST", &request.registry_url, headers, Some(body)).await?;
    if response.status >= 400 {
        return Err(HostError::new(
            "http_status",
            format!(
                "POST {} returned status {}",
                request.registry_url, response.status
            ),
        ));
    }
    Ok(serde_json::from_str(&response.body)
        .unwrap_or_else(|_| json!({ "status": response.status, "body": response.body })))
}

async fn self_update<H: Host>(host: &H, request: SelfUpdateReq) -> Result<Value, HostError> {
    if request.package.id != ID {
        return Err(HostError::new(
            "invalid_target",
            format!("self_update targets {ID}, got {}", request.package.id),
        ));
    }
    let bytes = registry::download_verified(host, &request.package).await?;
    let reload = PluginReloadReq {
        plugin_id: ID.to_owned(),
        wasm_base64: encode_base64(&bytes),
    };
    let _: Value = call_json(
        host,
        services::KERNEL_CONTROL,
        "schedule_reload_plugin",
        &reload,
    )
    .await?;
    Ok(json!({
        "scheduled": true,
        "target_version": request.package.version,
    }))
}

async fn ui_action<H: Host>(host: &H, request: UiActionReq) -> Result<Value, HostError> {
    if request.action_id == "refresh" {
        surface::refresh(host).await?;
        let installed = store::list(host).await?;
        return encode(&UiActionRes {
            ok: true,
            message: Some("refreshed".to_owned()),
            data: json!({ "installed": installed }),
        });
    }
    encode(&UiActionRes {
        ok: false,
        message: Some(format!("unsupported action {}", request.action_id)),
        data: Value::Null,
    })
}

fn unknown(service: &str, method: &str) -> HostError {
    HostError::new(
        "unknown_method",
        format!("unsupported call {service}.{method}"),
    )
}

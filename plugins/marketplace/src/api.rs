use std::collections::BTreeMap;

use nacho_contracts::marketplace::{
    InstallReq, InstalledListRes, InstalledRecord, PluginPackage, PublishReq, RemoveReq, SearchReq,
    SearchRes, SelfUpdateReq,
};
use nacho_contracts::protocol::{PluginLoadReq, PluginReloadReq, PluginUnloadReq};
use nacho_contracts::services;
use nacho_contracts::tools::{InvokeToolReq, InvokeToolRes};
use nacho_contracts::topics;
use nacho_contracts::ui::{UiActionReq, UiActionRes};
use serde_json::{Value, json};

use crate::catalog::{self, CatalogInstallReq, CatalogRecord, CatalogReq, CatalogRes};
use crate::checksum::encode_base64;
use crate::effects;
use crate::host::{Host, HostError, call_json, decode, encode};
use crate::manifest::{ID, VERSION};
use crate::registry;
use crate::store;
use crate::surface;

const FETCH_LIMIT: usize = 4000;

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
        "live_registry" => live_registry(host, input).await,
        "catalog" => catalog_items(host, decode(input)?).await,
        "install_catalog" => install_catalog(host, decode(input)?).await,
        "remove_catalog" => remove_catalog(host, decode(input)?).await,
        "invoke_tool" => invoke_tool(host, decode(input)?).await,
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
    let registry_url = match request.registry_url {
        Some(url) if !url.trim().is_empty() => url,
        _ => store::registry_url(host).await?,
    };
    let index = registry::fetch_index(host, &registry_url).await?;
    let query = request.query.to_lowercase();
    let packages: Vec<PluginPackage> = index
        .packages
        .into_iter()
        .filter(|package| matches_query(package, &query))
        .collect();
    encode(&SearchRes { packages })
}

async fn live_registry<H: Host>(host: &H, input: Value) -> Result<Value, HostError> {
    let query = input
        .get("query")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_lowercase();
    let registry_url = match input.get("registry_url").and_then(Value::as_str) {
        Some(url) if !url.trim().is_empty() => url.trim().to_owned(),
        _ => store::registry_url(host).await?,
    };
    let installed_ids: Vec<String> = store::list(host)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|record| record.id)
        .collect();
    match registry::fetch_index(host, &registry_url).await {
        Ok(index) => {
            let packages: Vec<PluginPackage> = index
                .packages
                .into_iter()
                .filter(|pkg| matches_query(pkg, &query))
                .collect();
            Ok(json!({
                "registry_url": registry_url,
                "online": true,
                "error": Value::Null,
                "packages": packages,
                "installed_ids": installed_ids,
            }))
        }
        Err(error) => Ok(json!({
            "registry_url": registry_url,
            "online": false,
            "error": error.message,
            "packages": [],
            "installed_ids": installed_ids,
        })),
    }
}

fn matches_query(package: &PluginPackage, query: &str) -> bool {
    query.is_empty()
        || package.id.to_lowercase().contains(query)
        || package.description.to_lowercase().contains(query)
}

async fn catalog_items<H: Host>(host: &H, request: CatalogReq) -> Result<Value, HostError> {
    let installed = store::catalog_list(host).await?;
    let installed_ids = installed.iter().map(|record| record.id.clone()).collect();
    let items = catalog::filter(&request.query, request.category.as_deref());
    encode(&CatalogRes {
        items,
        installed_ids,
        categories: catalog::categories(),
    })
}

async fn install_catalog<H: Host>(
    host: &H,
    request: CatalogInstallReq,
) -> Result<Value, HostError> {
    encode(&apply_catalog(host, &request.id).await?)
}

async fn apply_catalog<H: Host>(host: &H, id: &str) -> Result<UiActionRes, HostError> {
    let Some(item) = catalog::find(id) else {
        return Ok(failed(format!("unknown catalog item {id}")));
    };
    if store::catalog_get(host, id).await?.is_some() {
        return Ok(done(
            format!("{} is already installed", item.name),
            json!({ "id": id }),
        ));
    }
    effects::apply(host, item).await?;
    store::catalog_put(host, &CatalogRecord::from_item(item)).await?;
    surface::refresh(host).await?;
    emit_catalog(host, id).await?;
    Ok(done(
        format!("installed {}", item.name),
        json!({ "id": id, "kind": item.kind }),
    ))
}

async fn remove_catalog<H: Host>(host: &H, request: CatalogInstallReq) -> Result<Value, HostError> {
    encode(&revert_catalog(host, &request.id).await?)
}

async fn revert_catalog<H: Host>(host: &H, id: &str) -> Result<UiActionRes, HostError> {
    let Some(item) = catalog::find(id) else {
        return Ok(failed(format!("unknown catalog item {id}")));
    };
    if store::catalog_get(host, id).await?.is_some() {
        effects::reverse(host, item).await?;
        store::catalog_delete(host, id).await?;
    }
    surface::refresh(host).await?;
    emit_catalog(host, id).await?;
    Ok(done(format!("removed {}", item.name), json!({ "id": id })))
}

async fn invoke_tool<H: Host>(host: &H, request: InvokeToolReq) -> Result<Value, HostError> {
    let response = match request.tool_name.as_str() {
        "web_fetch" => web_fetch(host, &request.arguments).await?,
        "json_format" => json_format(&request.arguments)?,
        other => {
            return Err(HostError::new(
                "unknown_tool",
                format!("unsupported tool {other}"),
            ));
        }
    };
    encode(&response)
}

async fn web_fetch<H: Host>(host: &H, arguments: &Value) -> Result<InvokeToolRes, HostError> {
    let url = argument_str(arguments, "url")?;
    let response = registry::request(host, "GET", &url, BTreeMap::new(), None).await?;
    let output = truncate(&response.body, FETCH_LIMIT);
    Ok(tool_response(
        response.status < 400,
        format!("GET {url} -> {}", response.status),
        output,
    ))
}

fn json_format(arguments: &Value) -> Result<InvokeToolRes, HostError> {
    let raw = match arguments.get("input") {
        Some(Value::String(text)) => text.clone(),
        Some(value) => value.to_string(),
        None => {
            return Err(HostError::new(
                "missing_argument",
                "missing string argument input",
            ));
        }
    };
    match serde_json::from_str::<Value>(&raw) {
        Ok(value) => {
            let output = serde_json::to_string_pretty(&value)
                .map_err(|error| HostError::new("serialize", error.to_string()))?;
            Ok(tool_response(true, "valid json".to_owned(), output))
        }
        Err(error) => Ok(tool_response(
            false,
            "invalid json".to_owned(),
            error.to_string(),
        )),
    }
}

fn tool_response(ok: bool, summary: String, output: String) -> InvokeToolRes {
    InvokeToolRes {
        ok,
        summary,
        output,
        file_path: None,
        additions: 0,
        deletions: 0,
    }
}

fn argument_str(arguments: &Value, key: &str) -> Result<String, HostError> {
    arguments
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| HostError::new("missing_argument", format!("missing string argument {key}")))
}

fn truncate(text: &str, limit: usize) -> String {
    let mut output: String = text.chars().take(limit).collect();
    if text.chars().nth(limit).is_some() {
        output.push_str("\n[truncated]");
    }
    output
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
    let registry_url = match request.registry_url.clone() {
        Some(url) if !url.trim().is_empty() => url,
        _ => store::registry_url(host).await?,
    };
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
    match request.action_id.as_str() {
        "refresh" => refresh_action(host).await,
        "install_catalog" => install_catalog(host, catalog_request(&request.payload)?).await,
        "remove_catalog" => remove_catalog(host, catalog_request(&request.payload)?).await,
        "install_remote" => install_remote_action(host, &request.payload).await,
        "remove_remote" => remove_remote_action(host, &request.payload).await,
        "set_registry_url" => set_registry_action(host, &request.payload).await,
        "prompt" => encode(&prompt_action(&request.payload)),
        other => encode(&failed(format!("unsupported action {other}"))),
    }
}

async fn install_remote_action<H: Host>(host: &H, payload: &Value) -> Result<Value, HostError> {
    let req = catalog_request(payload)?;
    let registry_url = store::registry_url(host).await?;
    let install_req = InstallReq {
        id: req.id.clone(),
        registry_url: Some(registry_url),
        package: None,
    };
    match install(host, install_req).await {
        Ok(record) => {
            emit_catalog(host, &req.id).await?;
            encode(&done(format!("installed wasm plugin {}", req.id), record))
        }
        Err(error) => encode(&failed(error.message)),
    }
}

async fn remove_remote_action<H: Host>(host: &H, payload: &Value) -> Result<Value, HostError> {
    let req = catalog_request(payload)?;
    match remove(host, RemoveReq { id: req.id.clone() }).await {
        Ok(_) => {
            emit_catalog(host, &req.id).await?;
            encode(&done(
                format!("uninstalled wasm plugin {}", req.id),
                json!({ "id": req.id }),
            ))
        }
        Err(error) => encode(&failed(error.message)),
    }
}

async fn set_registry_action<H: Host>(host: &H, payload: &Value) -> Result<Value, HostError> {
    let url = payload
        .get("value")
        .or_else(|| payload.get("url"))
        .or_else(|| payload.pointer("/fields/market_registry_url"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let effective = store::set_registry_url(host, url).await?;
    emit_catalog(host, "registry_url").await?;
    encode(&done(
        format!("registry updated to {effective}"),
        json!({ "registry_url": effective }),
    ))
}

async fn refresh_action<H: Host>(host: &H) -> Result<Value, HostError> {
    surface::refresh(host).await?;
    let installed = store::list(host).await?;
    let catalog_installed = store::catalog_list(host).await?;
    encode(&UiActionRes {
        ok: true,
        message: Some("refreshed".to_owned()),
        data: json!({ "installed": installed, "catalog": catalog_installed }),
    })
}

fn prompt_action(payload: &Value) -> UiActionRes {
    let prompt = payload
        .get("prompt")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    UiActionRes {
        ok: true,
        message: Some("prompt ready".to_owned()),
        data: json!({ "prompt": prompt }),
    }
}

fn catalog_request(payload: &Value) -> Result<CatalogInstallReq, HostError> {
    let id = payload
        .get("id")
        .and_then(Value::as_str)
        .or_else(|| payload.as_str())
        .ok_or_else(|| HostError::new("missing_id", "catalog action requires an id"))?;
    Ok(CatalogInstallReq { id: id.to_owned() })
}

async fn emit_catalog<H: Host>(host: &H, id: &str) -> Result<(), HostError> {
    host.emit(
        topics::UI_UPDATED,
        json!({ "kind": "catalog", "plugin_id": ID, "item_id": id }),
    )
    .await
}

fn done(message: String, data: Value) -> UiActionRes {
    UiActionRes {
        ok: true,
        message: Some(message),
        data,
    }
}

fn failed(message: String) -> UiActionRes {
    UiActionRes {
        ok: false,
        message: Some(message),
        data: Value::Null,
    }
}

fn unknown(service: &str, method: &str) -> HostError {
    HostError::new(
        "unknown_method",
        format!("unsupported call {service}.{method}"),
    )
}

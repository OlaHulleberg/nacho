use super::{
    build_state, download_verified_wasm, emit_updated, find_catalog_entry, load_into_kernel,
    read_contracts_version,
};
use crate::host::{Host, HostError};
use crate::model::{CatalogStatus, InstallPluginReq, InstalledRecord, PluginReposStateRes};
use crate::{crypto, store};

pub(super) async fn install_plugin<H: Host>(
    host: &H,
    req: InstallPluginReq,
    method: &str,
) -> Result<PluginReposStateRes, HostError> {
    let installed = store::load_installed(host).await?;
    let pin = installed
        .get(&req.plugin_id)
        .filter(|_| method == "update_plugin" || req.repo_id.is_none());
    install(host, &req, pin).await?;
    emit_updated(host).await?;
    build_state(host).await
}

async fn install<H: Host>(
    host: &H,
    req: &InstallPluginReq,
    pin: Option<&InstalledRecord>,
) -> Result<(), HostError> {
    let wanted = req
        .repo_id
        .as_deref()
        .or_else(|| pin.map(|p| p.repo_id.as_str()));
    let (source, entry) = find_catalog_entry(host, &req.plugin_id, wanted).await?;
    if pin.is_some_and(|record| !record.matches_source(&source)) {
        return Err(HostError::new(
            "origin_mismatch",
            format!("{} must be updated from its original repository.", entry.id),
        ));
    }
    let host_version = read_contracts_version(host).await;
    if !crypto::is_compatible(&entry.min_contracts_version, &host_version) {
        return Err(HostError::new(
            "incompatible_host",
            format!(
                "{} {} requires host contracts >= {} (current: {host_version}).",
                entry.name, entry.version, entry.min_contracts_version
            ),
        ));
    }
    let wasm_b64 = download_verified_wasm(host, &source, &entry).await?;
    load_into_kernel(host, &entry.id, wasm_b64).await?;
    let mut installed = store::load_installed(host).await?;
    installed.insert(
        entry.id.clone(),
        InstalledRecord {
            plugin_id: entry.id,
            version: entry.version,
            repo_id: source.id,
            repo_public_key: source.public_key,
            sha256: entry.sha256,
        },
    );
    store::save_installed(host, &installed).await
}

pub(super) async fn update_all<H: Host>(host: &H) -> Result<PluginReposStateRes, HostError> {
    apply_available_updates(host, false).await?;
    build_state(host).await
}

pub(super) async fn apply_available_updates<H: Host>(
    host: &H,
    automatic: bool,
) -> Result<(), HostError> {
    let state = build_state(host).await?;
    let installed = store::load_installed(host).await?;
    let mut updated = 0;
    let mut failures = Vec::new();
    for item in state.catalog {
        if item.status != CatalogStatus::UpdateAvailable {
            continue;
        }
        let Some(origin) = installed.get(&item.id) else {
            if !automatic {
                failures.push(format!(
                    "{} has no recorded origin. Choose a repository to install it from first.",
                    item.id
                ));
            }
            continue;
        };
        let req = InstallPluginReq {
            plugin_id: item.id,
            repo_id: Some(origin.repo_id.clone()),
        };
        match install(host, &req, Some(origin)).await {
            Ok(()) => updated += 1,
            Err(err) => failures.push(format!(
                "{} ({}): {}",
                req.plugin_id, origin.repo_id, err.message
            )),
        }
    }
    if updated > 0 {
        emit_updated(host).await?;
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(HostError::new(
            "update_failed",
            format!(
                "{updated} updated. Failed updates:\n{}",
                failures.join("\n")
            ),
        ))
    }
}

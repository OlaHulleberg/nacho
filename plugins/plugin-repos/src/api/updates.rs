use std::collections::{BTreeMap, BTreeSet};

use super::{
    build_state, download_verified_wasm, emit_updated, find_catalog_entry, load_into_kernel,
    read_contracts_version,
};
use crate::host::{Host, HostError};
use crate::manifest::{ID, OFFICIAL_PUBLIC_KEY, OFFICIAL_REPO_ID};
use crate::model::{
    CatalogPlugin, CatalogStatus, InstallPluginReq, InstalledRecord, PluginReposStateRes,
    RepoSource,
};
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
    let record = InstalledRecord {
        plugin_id: entry.id.clone(),
        version: entry.version,
        repo_id: source.id,
        repo_public_key: source.public_key,
        sha256: entry.sha256,
    };
    if entry.id == ID {
        return install_self_plugin(host, &entry.id, wasm_b64, record).await;
    }
    load_into_kernel(host, &entry.id, wasm_b64).await?;
    let mut installed = store::load_installed(host).await?;
    installed.insert(entry.id, record);
    store::save_installed(host, &installed).await
}

async fn install_self_plugin<H: Host>(
    host: &H,
    plugin_id: &str,
    wasm_b64: String,
    record: InstalledRecord,
) -> Result<(), HostError> {
    let mut installed = store::load_installed(host).await?;
    let previous = installed.insert(plugin_id.to_owned(), record);
    store::save_installed(host, &installed).await?;
    if let Err(err) = load_into_kernel(host, plugin_id, wasm_b64).await {
        match previous {
            Some(prev) => {
                installed.insert(plugin_id.to_owned(), prev);
            }
            None => {
                installed.remove(plugin_id);
            }
        }
        let _ = store::save_installed(host, &installed).await;
        return Err(err);
    }
    Ok(())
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
    let pending: Vec<CatalogPlugin> = state
        .catalog
        .into_iter()
        .filter(|item| item.status == CatalogStatus::UpdateAvailable)
        .collect();
    let ordered = order_updates(pending);
    let mut updated = 0;
    let mut failures = Vec::new();
    for item in ordered {
        let (repo_id, pin) = match resolve_update_target(&item, &state.sources, &installed) {
            Ok(target) => target,
            Err(message) => {
                if !automatic {
                    failures.push(message);
                }
                continue;
            }
        };
        let req = InstallPluginReq {
            plugin_id: item.id,
            repo_id: Some(repo_id.clone()),
        };
        match install(host, &req, pin).await {
            Ok(()) => updated += 1,
            Err(err) => failures.push(format!("{} ({}): {}", req.plugin_id, repo_id, err.message)),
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

fn resolve_update_target<'a>(
    item: &CatalogPlugin,
    sources: &[RepoSource],
    installed: &'a BTreeMap<String, InstalledRecord>,
) -> Result<(String, Option<&'a InstalledRecord>), String> {
    if let Some(origin) = installed.get(&item.id) {
        return Ok((origin.repo_id.clone(), Some(origin)));
    }
    if is_pinned_official_source(sources, &item.repo_id) {
        return Ok((item.repo_id.clone(), None));
    }
    Err(format!(
        "{} has no recorded origin. Choose a repository to install it from first.",
        item.id
    ))
}

fn is_pinned_official_source(sources: &[RepoSource], repo_id: &str) -> bool {
    repo_id == OFFICIAL_REPO_ID
        && sources.iter().any(|source| {
            source.enabled
                && source.id == OFFICIAL_REPO_ID
                && source.public_key.eq_ignore_ascii_case(OFFICIAL_PUBLIC_KEY)
        })
}

pub(crate) fn order_updates(pending: Vec<CatalogPlugin>) -> Vec<CatalogPlugin> {
    let mut self_items = Vec::new();
    let mut items = Vec::new();
    for item in pending {
        if item.id == ID {
            self_items.push(item);
        } else {
            items.push(item);
        }
    }
    items.sort_by(|a, b| a.id.cmp(&b.id));
    let (adj, mut in_degree) = build_dependency_graph(&items);
    let mut remaining: BTreeSet<usize> = (0..items.len()).collect();
    let mut ready: BTreeSet<usize> = in_degree
        .iter()
        .enumerate()
        .filter_map(|(idx, &deg)| (deg == 0).then_some(idx))
        .collect();
    let mut slots: Vec<Option<CatalogPlugin>> = items.into_iter().map(Some).collect();
    let mut ordered = Vec::with_capacity(slots.len() + self_items.len());
    while !remaining.is_empty() {
        let Some(next) = pick_next_update(&mut ready, &remaining, &in_degree) else {
            break;
        };
        remaining.remove(&next);
        if let Some(item) = slots[next].take() {
            ordered.push(item);
        }
        for &dep in &adj[next] {
            if remaining.contains(&dep) {
                in_degree[dep] = in_degree[dep].saturating_sub(1);
                if in_degree[dep] == 0 {
                    ready.insert(dep);
                }
            }
        }
    }
    ordered.extend(self_items);
    ordered
}

fn build_dependency_graph(items: &[CatalogPlugin]) -> (Vec<BTreeSet<usize>>, Vec<usize>) {
    let mut providers: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (idx, item) in items.iter().enumerate() {
        for service in &item.provides {
            providers.entry(service.as_str()).or_default().push(idx);
        }
    }
    let mut adj = vec![BTreeSet::new(); items.len()];
    let mut in_degree = vec![0_usize; items.len()];
    for (consumer_idx, item) in items.iter().enumerate() {
        for required in &item.requires {
            let Some(provider_indices) = providers.get(required.as_str()) else {
                continue;
            };
            for &provider_idx in provider_indices {
                if provider_idx != consumer_idx && adj[provider_idx].insert(consumer_idx) {
                    in_degree[consumer_idx] += 1;
                }
            }
        }
    }
    (adj, in_degree)
}

fn pick_next_update(
    ready: &mut BTreeSet<usize>,
    remaining: &BTreeSet<usize>,
    in_degree: &[usize],
) -> Option<usize> {
    if let Some(idx) = ready.pop_first() {
        return Some(idx);
    }
    remaining
        .iter()
        .copied()
        .min_by_key(|&idx| (in_degree[idx], idx))
}

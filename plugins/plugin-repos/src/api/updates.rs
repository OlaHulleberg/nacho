use std::collections::{BTreeMap, BTreeSet};

use super::batch_fetch::{self, BatchCatalog, DownloadTarget, Prepared};
use super::{
    build_state, direct, download_verified_wasm, emit_updated, find_catalog_entry,
    read_contracts_version,
};
use crate::host::{Host, HostError, encode};
use nacho_contracts::protocol::PluginBatchReq;
use nacho_contracts::services;

use crate::manifest::{ID, OFFICIAL_PUBLIC_KEY, OFFICIAL_REPO_ID};
use crate::model::{
    CatalogPlugin, CatalogStatus, InstallPluginReq, InstallPluginsReq, InstallPluginsRes,
    InstalledRecord, PluginReposStateRes, RepoSource,
};
use crate::{crypto, store};

pub(super) async fn install_plugin<H: Host>(
    host: &H,
    req: InstallPluginReq,
    method: &str,
) -> Result<PluginReposStateRes, HostError> {
    let installed = store::load_installed(host).await?;
    let updating = method == "update_plugin"
        || installed.contains_key(&req.plugin_id)
        || super::read_kernel_status(host)
            .await
            .plugins
            .iter()
            .any(|p| p.id == req.plugin_id);
    let pin = installed
        .get(&req.plugin_id)
        .filter(|_| method == "update_plugin" || req.repo_id.is_none());
    let guard = host
        .live()
        .updating
        .start(std::slice::from_ref(&req.plugin_id))?;
    let _ = emit_updated(host).await;
    let outcome = match prepare(host, &req, pin).await {
        Ok(plugin) if plugin.direct => install_direct(host, plugin).await,
        Ok(plugin) => commit(host, vec![plugin], None).await,
        Err(error) => Err(error),
    };
    drop(guard);
    let mut state = complete(host, outcome, updating).await?;
    if updating && !req.skip_reconcile {
        report_update(host, &mut state, Some(&req.plugin_id)).await;
    }
    Ok(state)
}

async fn prepare<H: Host>(
    host: &H,
    req: &InstallPluginReq,
    pin: Option<&InstalledRecord>,
) -> Result<Prepared, HostError> {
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
    let wasm = download_verified_wasm(host, &source, &entry).await?;
    Ok(Prepared::new(&source, &entry, wasm))
}

#[derive(Default)]
struct Batch {
    updated: BTreeMap<String, String>,
    deferred: bool,
}

async fn install_direct<H: Host>(host: &H, plugin: Prepared) -> Result<Batch, HostError> {
    let (id, version) = direct::activate(host, plugin).await?;
    Ok(Batch {
        updated: BTreeMap::from([(id, version)]),
        deferred: false,
    })
}

async fn commit_selection<H: Host>(
    host: &H,
    prepared: Vec<Prepared>,
    failed: &mut Vec<String>,
) -> Result<Batch, HostError> {
    let (direct, listed): (Vec<_>, Vec<_>) = prepared.into_iter().partition(|item| item.direct);
    let mut batch = commit(host, listed, None).await?;
    for plugin in direct {
        let listed_id = plugin.artifact.plugin_id.clone();
        match install_direct(host, plugin).await {
            Ok(installed) => batch.updated.extend(installed.updated),
            Err(_) => failed.push(listed_id),
        }
    }
    Ok(batch)
}

async fn commit<H: Host>(
    host: &H,
    prepared: Vec<Prepared>,
    original: Option<&BTreeMap<String, InstalledRecord>>,
) -> Result<Batch, HostError> {
    if prepared.is_empty() {
        return Ok(Batch::default());
    }
    let mut installed = store::load_installed(host).await?;
    if original.is_some_and(|before| *before != installed) {
        return Ok(Batch::default());
    }
    let background = original.is_some();
    let mut updated = BTreeMap::new();
    let mut plugins = Vec::new();
    for Prepared {
        artifact, record, ..
    } in prepared
    {
        updated.insert(artifact.plugin_id.clone(), record.version.clone());
        installed.insert(artifact.plugin_id.clone(), record);
        plugins.push(artifact);
    }
    let receipt = Some(store::install_receipt(&installed)?);
    let request = PluginBatchReq {
        plugins,
        receipt,
        defer_if_busy: background,
    };
    let result = host
        .call(services::KERNEL_CONTROL, "install_batch", encode(&request)?)
        .await
        .map_err(|error| {
            if error.code == "superseded_by_bundled" {
                return error;
            }
            let detail = error.message.lines().next().unwrap_or("Activation failed");
            let hint = if matches!(error.code.as_str(), "unknown_method" | "incompatible_host") {
                "Check for a desktop update."
            } else {
                "See diagnostics for details."
            };
            HostError::new(
                "update_failed",
                format!("No plugins changed. {detail} {hint}"),
            )
        })?;
    if background && result["deferred"] == true {
        return Ok(Batch {
            deferred: true,
            ..Default::default()
        });
    }
    if result["committed"] != true {
        return Err(HostError::new(
            "update_failed",
            "Host did not confirm plugin activation.",
        ));
    }
    Ok(Batch {
        updated,
        deferred: false,
    })
}

pub(super) async fn update_all<H: Host>(host: &H) -> Result<PluginReposStateRes, HostError> {
    let mut state = apply_available_updates(host, None).await?;
    report_update(host, &mut state, None).await;
    Ok(state)
}

async fn report_update<H: Host>(host: &H, state: &mut PluginReposStateRes, owner: Option<&str>) {
    if !state.updated.is_empty()
        && let Ok(serde_json::Value::String(summary)) = host
            .call(
                super::UPDATER,
                "update_components",
                serde_json::json!({"count":state.updated.len(),"owner":owner}),
            )
            .await
    {
        state.update_summary = Some(summary);
    }
}

async fn complete<H: Host>(
    host: &H,
    outcome: Result<Batch, HostError>,
    manual: bool,
) -> Result<PluginReposStateRes, HostError> {
    let _ = emit_updated(host).await;
    let batch = outcome?;
    let mut state = build_state(host).await?;
    state.deferred = batch.deferred;
    state.updated = batch.updated;
    if manual && !state.updated.is_empty() {
        let count = state.updated.len();
        state.update_summary = Some(format!(
            "Updated {count} plugin{}",
            if count == 1 { "" } else { "s" }
        ));
        let event = serde_json::json!({"manual_plugins":state.updated});
        let _ = host
            .emit(nacho_contracts::topics::UPDATES_CHANGED, event)
            .await;
    }
    Ok(state)
}

enum PlannedUpdate {
    Fetch {
        plugin_id: String,
        repo_id: String,
        index: usize,
    },
    Skipped(String),
    Failed {
        plugin_id: String,
        message: String,
    },
}

pub(super) async fn install_plugins<H: Host>(
    host: &H,
    req: InstallPluginsReq,
) -> Result<InstallPluginsRes, HostError> {
    if req.plugins.is_empty() {
        return Ok(InstallPluginsRes::default());
    }
    let installed = store::load_installed(host).await?;
    let catalog = BatchCatalog::load(host).await?;
    let (targets, mut failed) = plan_install_targets(&catalog, &installed, req.plugins);
    if targets.is_empty() {
        return Ok(InstallPluginsRes {
            installed: Vec::new(),
            failed,
        });
    }
    let ids: Vec<String> = targets.iter().map(|t| t.entry.id.clone()).collect();
    let guard = host.live().updating.start(&ids)?;
    let _ = emit_updated(host).await;
    let responses = batch_fetch::download_many(host, &targets).await;
    let mut prepared = Vec::new();
    for (target, resp) in targets.iter().zip(responses) {
        match batch_fetch::verify_target(target, resp) {
            Ok(plugin) => prepared.push(plugin),
            Err(_) => failed.push(target.entry.id.clone()),
        }
    }
    let committed = commit_selection(host, prepared, &mut failed).await;
    drop(guard);
    let _ = emit_updated(host).await;
    let batch = committed?;
    Ok(InstallPluginsRes {
        installed: batch.updated.into_keys().collect(),
        failed,
    })
}

fn plan_install_targets(
    catalog: &BatchCatalog,
    installed: &BTreeMap<String, InstalledRecord>,
    reqs: Vec<InstallPluginReq>,
) -> (Vec<DownloadTarget>, Vec<String>) {
    let mut targets = Vec::new();
    let mut failed = Vec::new();
    for req in reqs {
        let pin = installed
            .get(&req.plugin_id)
            .filter(|_| req.repo_id.is_none());
        match catalog.build_target(&req, pin) {
            Ok(target) => targets.push(target),
            Err(_) => failed.push(req.plugin_id),
        }
    }
    let ordered_ids = order_target_ids(&targets);
    let mut by_id: BTreeMap<String, DownloadTarget> = targets
        .into_iter()
        .map(|target| (target.entry.id.clone(), target))
        .collect();
    let ordered = ordered_ids
        .into_iter()
        .filter_map(|id| by_id.remove(&id))
        .collect();
    (ordered, failed)
}

fn order_target_ids(targets: &[DownloadTarget]) -> Vec<String> {
    let items: Vec<CatalogPlugin> = targets
        .iter()
        .map(|target| CatalogPlugin {
            id: target.entry.id.clone(),
            name: target.entry.name.clone(),
            version: target.entry.version.clone(),
            summary: String::new(),
            category: String::new(),
            provides: target.entry.provides.clone(),
            requires: target.entry.requires.clone(),
            min_contracts_version: target.entry.min_contracts_version.clone(),
            wasm_url: target.url.clone(),
            sha256: target.entry.sha256.clone(),
            size_bytes: target.entry.size_bytes,
            source_url: String::new(),
            repo_id: target.source.id.clone(),
            repo_name: String::new(),
            repo_owner: String::new(),
            installed_version: None,
            status: CatalogStatus::Available,
            persisted_wasm: false,
            icon: None,
        })
        .collect();
    order_updates(items).into_iter().map(|i| i.id).collect()
}

pub(super) async fn apply_available_updates<H: Host>(
    host: &H,
    ids: Option<BTreeSet<String>>,
) -> Result<PluginReposStateRes, HostError> {
    let state = build_state(host).await?;
    if state.updates_available == 0 {
        return Ok(state);
    }
    let installed = store::load_installed(host).await?;
    let automatic = ids.is_some();
    let pending: Vec<CatalogPlugin> = state
        .catalog
        .into_iter()
        .filter(|item| item.status == CatalogStatus::UpdateAvailable)
        .filter(|item| {
            ids.as_ref().is_none_or(|ids| {
                ids.contains(&item.id)
                    && state.sources.iter().any(|source| {
                        source.id == item.repo_id && source.enabled && source.last_error.is_none()
                    })
            })
        })
        .collect();
    let ordered = order_updates(pending);
    let mut remaining_ids: Vec<String> = ordered.iter().map(|item| item.id.clone()).collect();
    let catalog = BatchCatalog::load(host).await?;
    let guard = host.live().updating.start(&remaining_ids)?;
    let _ = emit_updated(host).await;
    let (planned, targets) = plan_updates(&catalog, ordered, &state.sources, &installed, automatic);
    let responses = batch_fetch::download_many(host, &targets)
        .await
        .into_iter()
        .map(Some)
        .collect();
    let mut fetched = FetchedUpdates { targets, responses };
    let (prepared, failures) =
        collect_update_batch(host, &guard, &mut remaining_ids, planned, &mut fetched).await;
    let outcome = finish(host, prepared, failures, automatic.then_some(&installed)).await;
    drop(guard);
    complete(host, outcome, !automatic).await
}

struct FetchedUpdates {
    targets: Vec<DownloadTarget>,
    responses: Vec<Option<Result<nacho_contracts::http::HttpResponse, HostError>>>,
}

fn plan_updates(
    catalog: &BatchCatalog,
    ordered: Vec<CatalogPlugin>,
    sources: &[RepoSource],
    installed: &BTreeMap<String, InstalledRecord>,
    automatic: bool,
) -> (Vec<PlannedUpdate>, Vec<DownloadTarget>) {
    let mut planned = Vec::with_capacity(ordered.len());
    let mut targets = Vec::new();
    for item in ordered {
        let plugin_id = item.id.clone();
        let (repo_id, pin) = match resolve_update_target(&item, sources, installed) {
            Ok(target) => target,
            Err(message) => {
                planned.push(if automatic {
                    PlannedUpdate::Skipped(plugin_id)
                } else {
                    PlannedUpdate::Failed { plugin_id, message }
                });
                continue;
            }
        };
        let req = InstallPluginReq {
            plugin_id: plugin_id.clone(),
            repo_id: Some(repo_id.clone()),
            skip_reconcile: false,
        };
        match catalog.build_target(&req, pin) {
            Ok(target) => {
                let index = targets.len();
                targets.push(target);
                planned.push(PlannedUpdate::Fetch {
                    plugin_id,
                    repo_id,
                    index,
                });
            }
            Err(err) => planned.push(PlannedUpdate::Failed {
                plugin_id: plugin_id.clone(),
                message: format!("{plugin_id} ({repo_id}): {}", err.message),
            }),
        }
    }
    (planned, targets)
}

async fn collect_update_batch<H: Host>(
    host: &H,
    guard: &crate::host::Guard<'_>,
    remaining_ids: &mut Vec<String>,
    planned: Vec<PlannedUpdate>,
    fetched: &mut FetchedUpdates,
) -> (Vec<Prepared>, Vec<String>) {
    let mut prepared = Vec::new();
    let mut failures = Vec::new();
    for step in planned {
        let plugin_id = match step {
            PlannedUpdate::Skipped(id) => id,
            PlannedUpdate::Failed { plugin_id, message } => {
                failures.push(message);
                plugin_id
            }
            PlannedUpdate::Fetch {
                plugin_id,
                repo_id,
                index,
            } => {
                let resp = fetched
                    .responses
                    .get_mut(index)
                    .and_then(Option::take)
                    .unwrap_or_else(|| Err(HostError::new("http", "missing download response")));
                match batch_fetch::verify_target(&fetched.targets[index], resp) {
                    Ok(plugin) => prepared.push(plugin),
                    Err(err) => failures.push(format!("{plugin_id} ({repo_id}): {}", err.message)),
                }
                plugin_id
            }
        };
        remaining_ids.retain(|id| id != &plugin_id);
        if !remaining_ids.is_empty() {
            guard.remaining(remaining_ids);
            let _ = emit_updated(host).await;
        }
    }
    (prepared, failures)
}

async fn finish<H: Host>(
    host: &H,
    prepared: Vec<Prepared>,
    failures: Vec<String>,
    original: Option<&BTreeMap<String, InstalledRecord>>,
) -> Result<Batch, HostError> {
    if failures.is_empty() {
        commit(host, prepared, original).await
    } else {
        Err(HostError::new(
            "update_failed",
            format!(
                "No plugins changed. Failed downloads:\n{}",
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

use std::collections::{BTreeMap, BTreeSet};

use super::{
    build_state, download_verified_wasm, emit_updated, find_catalog_entry, read_contracts_version,
};
use crate::host::{Host, HostError, encode};
use nacho_contracts::protocol::{PluginArtifact, PluginBatchReq};
use nacho_contracts::services;

use crate::manifest::{ID, OFFICIAL_PUBLIC_KEY, OFFICIAL_REPO_ID};
use crate::model::{
    CatalogPlugin, CatalogStatus, InstallPluginReq, InstalledRecord, PluginReposStateRes,
    RepoSource,
};
use crate::{crypto, store};

type Prepared = (PluginArtifact, InstalledRecord);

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
        Ok(plugin) => commit(host, vec![plugin], None).await,
        Err(error) => Err(error),
    };
    drop(guard);
    let mut state = complete(host, outcome, updating).await?;
    if updating {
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
    let wasm_b64 = download_verified_wasm(host, &source, &entry).await?;
    let record = InstalledRecord {
        plugin_id: entry.id.clone(),
        version: entry.version,
        repo_id: source.id,
        repo_public_key: source.public_key,
        sha256: entry.sha256,
    };
    let artifact = PluginArtifact {
        plugin_id: entry.id,
        version: record.version.clone(),
        min_contracts_version: entry.min_contracts_version,
        sha256: record.sha256.clone(),
        wasm_base64: wasm_b64,
    };
    Ok((artifact, record))
}

#[derive(Default)]
struct Batch {
    updated: BTreeMap<String, String>,
    deferred: bool,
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
    for (artifact, record) in prepared {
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
    apply_available_updates(host, None).await
}

pub(super) async fn update_everything<H: Host>(host: &H) -> Result<PluginReposStateRes, HostError> {
    let mut state = update_all(host).await?;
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

enum UpdateStep {
    Ready(Box<Prepared>),
    Skipped,
    Failed(String),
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
    let guard = host.live().updating.start(&remaining_ids)?;
    let _ = emit_updated(host).await;

    let mut prepared = Vec::new();
    let mut failures = Vec::new();
    for item in ordered {
        let plugin_id = item.id.clone();
        match apply_single_update(host, item, &state.sources, &installed, automatic).await {
            UpdateStep::Ready(plugin) => prepared.push(*plugin),
            UpdateStep::Skipped => {}
            UpdateStep::Failed(message) => failures.push(message),
        }
        remaining_ids.retain(|id| id != &plugin_id);
        if !remaining_ids.is_empty() {
            guard.remaining(&remaining_ids);
            let _ = emit_updated(host).await;
        }
    }
    let outcome = finish(host, prepared, failures, automatic.then_some(&installed)).await;
    drop(guard);
    complete(host, outcome, !automatic).await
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

async fn apply_single_update<H: Host>(
    host: &H,
    item: CatalogPlugin,
    sources: &[RepoSource],
    installed: &BTreeMap<String, InstalledRecord>,
    automatic: bool,
) -> UpdateStep {
    let (repo_id, pin) = match resolve_update_target(&item, sources, installed) {
        Ok(target) => target,
        Err(message) => {
            return if automatic {
                UpdateStep::Skipped
            } else {
                UpdateStep::Failed(message)
            };
        }
    };
    let req = InstallPluginReq {
        plugin_id: item.id,
        repo_id: Some(repo_id.clone()),
    };
    match prepare(host, &req, pin).await {
        Ok(plugin) => UpdateStep::Ready(Box::new(plugin)),
        Err(err) => UpdateStep::Failed(format!("{} ({}): {}", req.plugin_id, repo_id, err.message)),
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

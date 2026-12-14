use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, OnceLock};

use nacho_contracts::model_catalog::{CatalogProviderRef, CatalogRefreshReq, CatalogRefreshRes};
use nacho_contracts::providers::{
    KeySource, ProviderPreset, ProviderStateRes, non_default_account_id,
};
use nacho_contracts::services;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::api::{base_url, emit, migrate_stale_active, reload, required_registered};
use crate::host::{Host, HostError, decode, encode, join_all};
use crate::models_fetch::{self, FetchedModels};
use crate::presets;
use crate::state::{self, LoadedState};
use crate::store::{self, ActiveChoice, ProviderConfig};

pub(crate) const MODEL_SYNC_TTL_MS: u64 = 300_000;
const FAILURE_COOLDOWN_BASE_MS: u64 = 60_000;

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct RefreshModelsReq {
    pub provider_id: Option<String>,
    pub account_id: Option<String>,
}

pub(crate) fn decode_refresh_req(input: Value) -> Result<RefreshModelsReq, HostError> {
    if input.is_null() {
        Ok(RefreshModelsReq::default())
    } else {
        decode(input)
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) fn now_ms() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|dur| u64::try_from(dur.as_millis()).ok())
        .unwrap_or(0)
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) fn now_ms() -> u64 {
    0
}

pub(crate) fn is_stale(config: &ProviderConfig, current_ms: u64) -> bool {
    if !config.models_synced {
        return true;
    }
    if current_ms == 0 {
        return false;
    }
    config.models_synced_at_ms == 0
        || current_ms.saturating_sub(config.models_synced_at_ms) >= MODEL_SYNC_TTL_MS
}

pub(crate) fn clear_fetched_models(config: &mut ProviderConfig) {
    config.fetched_models.clear();
    config.fetched_labels.clear();
    config.fetched_reasoning.clear();
    config.fetched_vision.clear();
    config.models_synced = false;
    config.models_synced_at_ms = 0;
}

pub(crate) fn apply_fetched_models(
    config: &mut ProviderConfig,
    fetched: FetchedModels,
    synced_at_ms: u64,
) -> bool {
    let changed = config.fetched_models != fetched.models
        || config.fetched_labels != fetched.labels
        || config.fetched_reasoning != fetched.reasoning
        || config.fetched_vision != fetched.vision;
    config.fetched_models = fetched.models;
    config.fetched_labels = fetched.labels;
    config.fetched_reasoning = fetched.reasoning;
    config.fetched_vision = fetched.vision;
    config.models_synced = true;
    config.models_synced_at_ms = synced_at_ms;
    changed
}

pub(crate) async fn sync_provider_models<H: Host>(
    host: &H,
    preset: &ProviderPreset,
    config: &mut ProviderConfig,
) {
    if let Some(fetched) = models_fetch::fetch_live_models(host, preset, config, true).await
        && !fetched.models.is_empty()
    {
        clear_backoff(&preset.id);
        apply_fetched_models(config, fetched, now_ms());
    }
}

pub(crate) async fn refresh_models<H: Host>(
    host: &H,
    request: RefreshModelsReq,
    force: bool,
) -> Result<(ProviderStateRes, bool), HostError> {
    let loaded = state::load(host).await?;
    let now = now_ms();
    let targets = collect_targets(host, &loaded, &request, force, now).await?;
    if force {
        clear_targets_backoff(&targets);
    }
    let (targets, _guard) = acquire_in_flight(targets, force);
    if targets.is_empty() {
        return Ok((state::build(&loaded), false));
    }
    let any_changed = execute_targets(host, targets, force, now, &loaded.active).await;
    if force || any_changed {
        refresh_catalog(host, &loaded, force).await;
        emit(host).await?;
    }
    Ok((reload(host).await?, any_changed))
}

pub(crate) fn encode_sync_res(state: &ProviderStateRes, changed: bool) -> Result<Value, HostError> {
    let mut value = encode(state)?;
    if let Some(obj) = value.as_object_mut() {
        obj.insert("changed".to_owned(), json!(changed));
    }
    Ok(value)
}

struct SyncTarget {
    preset: ProviderPreset,
    account_id: Option<String>,
    config: ProviderConfig,
}

impl SyncTarget {
    fn guard_key(&self) -> String {
        match self.account_id.as_deref() {
            Some(acct) => format!("{}:{acct}", self.preset.id),
            None => self.preset.id.clone(),
        }
    }
}

async fn collect_targets<H: Host>(
    host: &H,
    loaded: &LoadedState,
    request: &RefreshModelsReq,
    force: bool,
    now: u64,
) -> Result<Vec<SyncTarget>, HostError> {
    if let Some(provider_id) = presets::non_empty(request.provider_id.as_deref()) {
        return collect_single_target(
            host,
            loaded,
            &provider_id,
            non_default_account_id(request.account_id.as_deref()),
            (force, now),
        )
        .await;
    }
    collect_all_connected_targets(host, loaded, force, now).await
}

async fn collect_single_target<H: Host>(
    host: &H,
    loaded: &LoadedState,
    provider_id: &str,
    account_id: Option<String>,
    (force, now): (bool, u64),
) -> Result<Vec<SyncTarget>, HostError> {
    let preset = if force {
        required_registered(loaded, provider_id)?
    } else {
        let Some(preset) = state::find_registered(loaded, provider_id) else {
            return Ok(Vec::new());
        };
        preset
    };
    let config = store::load_config(host, &preset.id, account_id.as_deref())
        .await?
        .unwrap_or_default();
    if presets::key_source(preset, Some(&config)) == KeySource::Missing {
        return Ok(Vec::new());
    }
    let target = SyncTarget {
        preset: preset.clone(),
        account_id,
        config,
    };
    if !force && (!is_stale(&target.config, now) || in_failure_cooldown(&target.guard_key(), now)) {
        return Ok(Vec::new());
    }
    Ok(vec![target])
}

async fn collect_all_connected_targets<H: Host>(
    host: &H,
    loaded: &LoadedState,
    force: bool,
    now: u64,
) -> Result<Vec<SyncTarget>, HostError> {
    let mut targets = Vec::new();
    for preset in loaded.registered.values() {
        let config = loaded.configs.get(&preset.id).cloned().unwrap_or_default();
        if presets::key_source(preset, Some(&config)) == KeySource::Missing {
            continue;
        }
        let target = SyncTarget {
            preset: preset.clone(),
            account_id: None,
            config,
        };
        if force || (is_stale(&target.config, now) && !in_failure_cooldown(&target.guard_key(), now)) {
            targets.push(target);
        }
    }
    if let Some(account_id) = loaded.active.account_id.clone()
        && let Some(preset) = loaded.registered.get(&loaded.active.provider_id)
    {
        let config = store::load_config(host, &preset.id, Some(account_id.as_str()))
            .await?
            .unwrap_or_default();
        let target = SyncTarget {
            preset: preset.clone(),
            account_id: Some(account_id),
            config,
        };
        if presets::key_source(preset, Some(&target.config)) != KeySource::Missing
            && (force
                || (is_stale(&target.config, now)
                    && !in_failure_cooldown(&target.guard_key(), now)))
        {
            targets.push(target);
        }
    }
    Ok(targets)
}

enum FetchUnit {
    Single(usize),
    Batch {
        service: String,
        indices: Vec<usize>,
    },
}

fn partition_fetch_units(targets: &[SyncTarget]) -> Vec<FetchUnit> {
    let mut by_service: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let mut units = Vec::new();
    for (idx, target) in targets.iter().enumerate() {
        let service = target.preset.service.trim();
        if service.is_empty() {
            units.push(FetchUnit::Single(idx));
        } else {
            by_service.entry(service.to_owned()).or_default().push(idx);
        }
    }
    for (service, indices) in by_service {
        if indices.len() >= 2 {
            units.push(FetchUnit::Batch { service, indices });
        } else if let Some(&idx) = indices.first() {
            units.push(FetchUnit::Single(idx));
        }
    }
    units
}

async fn run_fetch_unit<H: Host>(
    host: &H,
    targets: &[SyncTarget],
    unit: FetchUnit,
    force: bool,
) -> Vec<(usize, Option<FetchedModels>)> {
    match unit {
        FetchUnit::Single(idx) => {
            let target = &targets[idx];
            let res =
                models_fetch::fetch_live_models(host, &target.preset, &target.config, force).await;
            vec![(idx, res)]
        }
        FetchUnit::Batch { service, indices } => {
            let batch: Vec<(&ProviderPreset, &ProviderConfig)> = indices
                .iter()
                .map(|&idx| (&targets[idx].preset, &targets[idx].config))
                .collect();
            let results = models_fetch::fetch_service_batch(host, &service, &batch, force).await;
            indices.into_iter().zip(results).collect()
        }
    }
}

async fn fetch_all_targets<H: Host>(
    host: &H,
    targets: &[SyncTarget],
    force: bool,
) -> Vec<Option<FetchedModels>> {
    let units = partition_fetch_units(targets);
    let grouped = join_all(
        units
            .into_iter()
            .map(|unit| run_fetch_unit(host, targets, unit, force))
            .collect(),
    )
    .await;
    let mut fetched: Vec<Option<FetchedModels>> = (0..targets.len()).map(|_| None).collect();
    for batch in grouped {
        for (idx, item) in batch {
            if let Some(slot) = fetched.get_mut(idx) {
                *slot = item;
            }
        }
    }
    fetched
}

async fn execute_targets<H: Host>(
    host: &H,
    targets: Vec<SyncTarget>,
    force: bool,
    started_ms: u64,
    active: &ActiveChoice,
) -> bool {
    let fetched = fetch_all_targets(host, &targets, force).await;
    let synced_at = now_ms().max(started_ms);
    let mut any_changed = false;
    for (mut target, maybe_live) in targets.into_iter().zip(fetched) {
        let key = target.guard_key();
        let Some(live) = maybe_live.filter(|item| !item.models.is_empty()) else {
            record_failure(&key, synced_at);
            continue;
        };
        let Ok(latest) = store::load_config(host, &target.preset.id, target.account_id.as_deref()).await else {
            continue;
        };
        let latest = latest.unwrap_or_default();
        if latest.api_key != target.config.api_key || latest.base_url != target.config.base_url {
            continue;
        }
        target.config = latest;
        clear_backoff(&key);
        let changed = apply_fetched_models(&mut target.config, live, synced_at);
        let _ = store::save_config(
            host,
            &target.preset.id,
            target.account_id.as_deref(),
            &target.config,
        )
        .await;
        let migrated = migrate_stale_active(
            host,
            &target.preset.id,
            target.account_id.as_deref(),
            &target.config.fetched_models,
            Some(active),
        )
        .await
        .unwrap_or(false);
        any_changed |= changed || migrated;
    }
    any_changed
}

async fn refresh_catalog<H: Host>(host: &H, loaded: &LoadedState, force: bool) {
    let providers = loaded
        .presets
        .iter()
        .map(|preset| CatalogProviderRef {
            id: preset.id.clone(),
            base_url: base_url(preset, loaded.configs.get(&preset.id)),
        })
        .collect();
    let req = CatalogRefreshReq {
        providers,
        force,
        defer: true,
    };
    let _ = crate::host::call_json::<_, _, CatalogRefreshRes>(
        host,
        services::MODEL_CATALOG,
        "refresh",
        &req,
    )
    .await;
}

#[derive(Clone, Copy)]
struct BackoffEntry {
    last_attempt_ms: u64,
    failures: u32,
}

fn backoff_map() -> &'static Mutex<BTreeMap<String, BackoffEntry>> {
    static BACKOFF: OnceLock<Mutex<BTreeMap<String, BackoffEntry>>> = OnceLock::new();
    BACKOFF.get_or_init(|| Mutex::new(BTreeMap::new()))
}

fn cooldown_ms(failures: u32) -> u64 {
    let shift = failures.saturating_sub(1).min(4);
    FAILURE_COOLDOWN_BASE_MS
        .saturating_mul(1_u64 << shift)
        .min(MODEL_SYNC_TTL_MS)
}

fn in_failure_cooldown(key: &str, current_ms: u64) -> bool {
    if current_ms == 0 {
        return false;
    }
    let map = backoff_map()
        .lock()
        .unwrap_or_else(|err| err.into_inner());
    map.get(key).is_some_and(|entry| {
        current_ms.saturating_sub(entry.last_attempt_ms) < cooldown_ms(entry.failures)
    })
}

fn record_failure(key: &str, current_ms: u64) {
    if current_ms == 0 {
        return;
    }
    let mut map = backoff_map()
        .lock()
        .unwrap_or_else(|err| err.into_inner());
    let failures = map
        .get(key)
        .map_or(1, |entry| entry.failures.saturating_add(1));
    map.insert(
        key.to_owned(),
        BackoffEntry {
            last_attempt_ms: current_ms,
            failures,
        },
    );
}

pub(crate) fn clear_backoff(provider_id: &str) {
    let prefix = format!("{provider_id}:");
    let mut map = backoff_map()
        .lock()
        .unwrap_or_else(|err| err.into_inner());
    map.retain(|key, _| key != provider_id && !key.starts_with(&prefix));
}

fn clear_targets_backoff(targets: &[SyncTarget]) {
    let mut map = backoff_map()
        .lock()
        .unwrap_or_else(|err| err.into_inner());
    for target in targets {
        map.remove(&target.guard_key());
    }
}

fn in_flight_set() -> &'static Mutex<BTreeSet<String>> {
    static IN_FLIGHT: OnceLock<Mutex<BTreeSet<String>>> = OnceLock::new();
    IN_FLIGHT.get_or_init(|| Mutex::new(BTreeSet::new()))
}

pub(crate) struct InFlightGuard {
    keys: Vec<String>,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        let mut set = in_flight_set()
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        for key in &self.keys {
            set.remove(key);
        }
    }
}

fn acquire_in_flight(targets: Vec<SyncTarget>, force: bool) -> (Vec<SyncTarget>, InFlightGuard) {
    let mut set = in_flight_set()
        .lock()
        .unwrap_or_else(|err| err.into_inner());
    let mut acquired = Vec::with_capacity(targets.len());
    let mut keys = Vec::with_capacity(targets.len());
    for target in targets {
        let key = target.guard_key();
        if set.insert(key.clone()) {
            keys.push(key);
            acquired.push(target);
        } else if force {
            acquired.push(target);
        }
    }
    (acquired, InFlightGuard { keys })
}

#[cfg(test)]
pub(crate) fn lock_in_flight_for_test(key: &str) -> InFlightGuard {
    let mut set = in_flight_set()
        .lock()
        .unwrap_or_else(|err| err.into_inner());
    set.insert(key.to_owned());
    InFlightGuard {
        keys: vec![key.to_owned()],
    }
}

use super::{BackoffEntry, SyncTarget, cooldown_ms};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, OnceLock};

fn backoff_map() -> &'static Mutex<BTreeMap<String, BackoffEntry>> {
    static BACKOFF: OnceLock<Mutex<BTreeMap<String, BackoffEntry>>> = OnceLock::new();
    BACKOFF.get_or_init(|| Mutex::new(BTreeMap::new()))
}

pub(super) fn in_failure_cooldown(key: &str, current_ms: u64) -> bool {
    if current_ms == 0 {
        return false;
    }
    let map = backoff_map().lock().unwrap_or_else(|err| err.into_inner());
    map.get(key).is_some_and(|entry| {
        current_ms.saturating_sub(entry.last_attempt_ms) < cooldown_ms(entry.failures)
    })
}

pub(super) fn record_failure(key: &str, current_ms: u64) {
    if current_ms == 0 {
        return;
    }
    let mut map = backoff_map().lock().unwrap_or_else(|err| err.into_inner());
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
    let mut map = backoff_map().lock().unwrap_or_else(|err| err.into_inner());
    map.retain(|key, _| key != provider_id && !key.starts_with(&prefix));
}

pub(super) fn clear_targets_backoff(targets: &[SyncTarget]) {
    let mut map = backoff_map().lock().unwrap_or_else(|err| err.into_inner());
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

pub(super) fn acquire_in_flight(
    targets: Vec<SyncTarget>,
    force: bool,
) -> (Vec<SyncTarget>, InFlightGuard) {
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

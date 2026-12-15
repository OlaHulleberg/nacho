use super::{BackoffEntry, SyncTarget, cooldown_ms};
use nacho_sdk::ephemeral::{Ephemeral, Lease};

const BACKOFF: Ephemeral = Ephemeral("provider_sync_backoff");
const FLIGHTS: Ephemeral = Ephemeral("provider_sync_flights");

pub(super) fn in_failure_cooldown(key: &str, now: u64) -> bool {
    now != 0
        && BACKOFF
            .get::<BackoffEntry>(key)
            .ok()
            .flatten()
            .is_some_and(|entry| {
                now.saturating_sub(entry.last_attempt_ms) < cooldown_ms(entry.failures)
            })
}

pub(super) fn record_failure(key: &str, now: u64) {
    if now != 0 {
        let _ = BACKOFF.update(key, |entry: &mut BackoffEntry| {
            entry.last_attempt_ms = now;
            entry.failures = entry.failures.saturating_add(1);
        });
    }
}

pub(crate) fn clear_backoff(id: &str) {
    let _ = BACKOFF.remove(id);
    if let Ok(entries) = BACKOFF.entries(&format!("{id}:")) {
        for (key, _) in entries {
            let _ = BACKOFF.remove(&key);
        }
    }
}

pub(super) fn clear_targets_backoff(targets: &[SyncTarget]) {
    for target in targets {
        let _ = BACKOFF.remove(&target.guard_key());
    }
}

pub(super) fn acquire_in_flight(
    mut targets: Vec<SyncTarget>,
    force: bool,
) -> (Vec<SyncTarget>, Vec<Lease>) {
    let mut leases = Vec::new();
    targets.retain(|target| {
        if let Ok(Some(lease)) = FLIGHTS.claim(&target.guard_key(), true) {
            leases.push(lease);
            true
        } else {
            force
        }
    });
    (targets, leases)
}

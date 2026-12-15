use std::collections::BTreeMap;
use std::sync::{LazyLock, Mutex};

use super::STATUS_PROBE_INTERVAL_MS;

static ACTIVE_TURNS: LazyLock<Mutex<BTreeMap<String, usize>>> =
    LazyLock::new(|| Mutex::new(BTreeMap::new()));
static LAST_PROBED_MS: LazyLock<Mutex<BTreeMap<String, u64>>> =
    LazyLock::new(|| Mutex::new(BTreeMap::new()));

pub(crate) struct LocalTurnGuard {
    session_id: String,
}

impl Drop for LocalTurnGuard {
    fn drop(&mut self) {
        let mut guard = ACTIVE_TURNS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(count) = guard.get_mut(&self.session_id) {
            if *count <= 1 {
                guard.remove(&self.session_id);
            } else {
                *count -= 1;
            }
        }
    }
}

pub(crate) fn begin_local_turn(session_id: &str) -> LocalTurnGuard {
    let mut guard = ACTIVE_TURNS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *guard.entry(session_id.to_owned()).or_insert(0) += 1;
    LAST_PROBED_MS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .remove(session_id);
    LocalTurnGuard {
        session_id: session_id.to_owned(),
    }
}

pub(crate) fn has_active_turns() -> bool {
    !ACTIVE_TURNS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .is_empty()
}

pub(crate) fn is_local_turn_active(session_id: &str) -> bool {
    ACTIVE_TURNS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(session_id)
        .is_some_and(|&count| count > 0)
}

pub(super) fn should_probe_remote(session_id: &str) -> bool {
    let now = crate::release::now_ms().max(0) as u64;
    let mut guard = LAST_PROBED_MS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(&prev) = guard.get(session_id)
        && now > 0
        && now.saturating_sub(prev) < STATUS_PROBE_INTERVAL_MS
    {
        return false;
    }
    guard.insert(session_id.to_owned(), now);
    true
}

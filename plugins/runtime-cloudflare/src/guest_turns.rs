use nacho_sdk::ephemeral::{Ephemeral, Lease};

const ACTIVE: Ephemeral = Ephemeral("runtime_cloudflare_turns");
const PROBES: Ephemeral = Ephemeral("runtime_cloudflare_probes");

pub(crate) fn begin_local_turn(session_id: &str) -> Option<Lease> {
    let _ = PROBES.remove(session_id);
    let n = Ephemeral("runtime_cloudflare_meta")
        .increment("sequence", 0)
        .ok()?;
    ACTIVE.claim(&n.to_string(), session_id).ok()?
}

pub(crate) fn has_active_turns() -> bool {
    ACTIVE.entries("").is_ok_and(|entries| !entries.is_empty())
}

pub(super) fn is_local_turn_active(session_id: &str) -> bool {
    ACTIVE
        .entries("")
        .is_ok_and(|entries| entries.iter().any(|(_, id)| id == session_id))
}

pub(super) fn should_probe_remote(session_id: &str) -> bool {
    let now = crate::release::now_ms().max(0) as u64;
    let Ok(Some(_probe)) = Ephemeral("runtime_cloudflare_probing").claim(session_id, true) else {
        return false;
    };
    if let Ok(Some(prev)) = PROBES.get::<u64>(session_id)
        && now > 0
        && now.saturating_sub(prev) < super::STATUS_PROBE_INTERVAL_MS
    {
        return false;
    }
    let _ = PROBES.put(session_id, now);
    true
}

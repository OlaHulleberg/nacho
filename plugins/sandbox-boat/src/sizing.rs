use std::collections::BTreeMap;

use nacho_contracts::exec::ComputeTier;

use crate::client::{self, BoatConfig, BoatLimitsRes, BoatSandboxRecord};
use crate::host::{Host, HostError};
use crate::hydrate::BoatSessionState;
use crate::manifest::{CONFIG_KEY, NAMESPACE, SESSIONS_NAMESPACE};
use crate::store;

struct TierIntent {
    requested: Option<ComputeTier>,
    candidates: Vec<String>,
}

pub(crate) async fn ensure_session_ready<H: Host>(
    host: &H,
    cfg: &mut BoatConfig,
    session_id: &str,
    compute_tier: Option<ComputeTier>,
) -> Result<BoatSessionState, HostError> {
    let existing = store::get::<BoatSessionState, _>(host, SESSIONS_NAMESPACE, session_id).await?;
    let next_generation = existing
        .as_ref()
        .map_or(0, |s| s.generation.saturating_add(1));
    let desired = tier_to_machine(compute_tier, &cfg.machine_type);
    let intent = TierIntent {
        requested: compute_tier,
        candidates: candidate_machines(desired, &cfg.available_machine_types),
    };
    if let Some(existing) = existing
        && let Some(record) = client::get_sandbox(host, cfg, &existing.sandbox_id).await?
        && let Some(reused) =
            reuse_or_resize_session(host, cfg, session_id, existing, (&record, &intent)).await?
    {
        return Ok(reused);
    }
    let target = intent
        .candidates
        .first()
        .map_or("small", String::as_str)
        .to_owned();
    let (created, resolved) =
        create_with_fallback(host, cfg, session_id, next_generation, &intent.candidates).await?;
    record_fallback_cap(host, cfg, &target, &resolved).await;
    let state = BoatSessionState {
        sandbox_id: created.id,
        generation: next_generation,
        machine_type: resolved,
        hydrated: false,
        synced_hashes: BTreeMap::new(),
    };
    store::put(host, SESSIONS_NAMESPACE, session_id, &state).await?;
    Ok(state)
}

async fn reuse_or_resize_session<H: Host>(
    host: &H,
    cfg: &mut BoatConfig,
    session_id: &str,
    mut existing: BoatSessionState,
    ctx: (&BoatSandboxRecord, &TierIntent),
) -> Result<Option<BoatSessionState>, HostError> {
    let (record, intent) = ctx;
    let current = effective_session_machine(&existing, record, cfg).to_owned();
    let target = intent.candidates.first().map_or("small", String::as_str);
    if client::is_active_state(&record.state) || client::is_waking_state(&record.state) {
        if intent.requested.is_some() && machine_rank(target) > machine_rank(&current) {
            client::stop_sandbox(host, cfg, &existing.sandbox_id).await?;
            let resolved =
                resume_with_fallback(host, cfg, &existing.sandbox_id, &intent.candidates).await?;
            record_fallback_cap(host, cfg, target, &resolved).await;
            existing.machine_type = resolved;
            store::put(host, SESSIONS_NAMESPACE, session_id, &existing).await?;
            return Ok(Some(existing));
        }
        if existing.machine_type != current {
            existing.machine_type = current;
            store::put(host, SESSIONS_NAMESPACE, session_id, &existing).await?;
        }
        return Ok(Some(existing));
    }
    if matches!(record.state.as_str(), "stopped" | "archived") {
        let mut resume_candidates = intent.candidates.clone();
        if !resume_candidates.contains(&current) {
            resume_candidates.push(current);
        }
        let resolved =
            resume_with_fallback(host, cfg, &existing.sandbox_id, &resume_candidates).await?;
        record_fallback_cap(host, cfg, target, &resolved).await;
        existing.machine_type = resolved;
        store::put(host, SESSIONS_NAMESPACE, session_id, &existing).await?;
        return Ok(Some(existing));
    }
    Ok(None)
}

async fn create_with_fallback<H: Host>(
    host: &H,
    cfg: &BoatConfig,
    session_id: &str,
    generation: u64,
    candidates: &[String],
) -> Result<(BoatSandboxRecord, String), HostError> {
    let mut last_err = None;
    for (idx, machine) in candidates.iter().enumerate() {
        let idem_key = format!("nacho-{session_id}-{machine}-g{generation}");
        match client::create_sandbox(host, cfg, session_id, machine, &idem_key).await {
            Ok(rec) => return Ok((rec, machine.clone())),
            Err(err) if idx + 1 < candidates.len() && is_tier_fallback_error(&err) => {
                last_err = Some(err);
            }
            Err(err) => return Err(err),
        }
    }
    Err(last_err.unwrap_or_else(|| HostError::new("boat_http", "failed creating Boat VM")))
}

async fn resume_with_fallback<H: Host>(
    host: &H,
    cfg: &BoatConfig,
    sandbox_id: &str,
    candidates: &[String],
) -> Result<String, HostError> {
    let mut last_err = None;
    for (idx, machine) in candidates.iter().enumerate() {
        match client::resume_sandbox(host, cfg, sandbox_id, machine).await {
            Ok(()) => return Ok(machine.clone()),
            Err(err) if idx + 1 < candidates.len() && is_tier_fallback_error(&err) => {
                last_err = Some(err);
            }
            Err(err) => return Err(err),
        }
    }
    Err(last_err.unwrap_or_else(|| HostError::new("boat_http", "failed resuming Boat VM")))
}

async fn record_fallback_cap<H: Host>(
    host: &H,
    cfg: &mut BoatConfig,
    target: &str,
    resolved: &str,
) {
    let resolved_rank = machine_rank(resolved);
    if machine_rank(target) <= resolved_rank {
        return;
    }
    let cap: Vec<String> = ["small", "default", "large"]
        .into_iter()
        .filter(|m| machine_rank(m) <= resolved_rank)
        .map(str::to_owned)
        .collect();
    if cfg.available_machine_types != cap {
        cfg.available_machine_types = cap;
        let _ = store::put(host, NAMESPACE, CONFIG_KEY, cfg).await;
    }
}

fn is_tier_fallback_error(err: &HostError) -> bool {
    err.message.contains("HTTP 400")
        || err.message.contains("HTTP 403")
        || err.message.contains("HTTP 422")
}

fn tier_to_machine(tier: Option<ComputeTier>, default_machine: &str) -> &str {
    match tier {
        Some(ComputeTier::Small) => "small",
        Some(ComputeTier::Standard) => "default",
        Some(ComputeTier::Large) => "large",
        None => default_machine,
    }
}

fn machine_rank(machine: &str) -> u8 {
    match machine {
        "large" => 2,
        "default" => 1,
        _ => 0,
    }
}

fn candidate_machines(desired: &str, available: &[String]) -> Vec<String> {
    let base: &[&str] = match desired {
        "large" => &["large", "default", "small"],
        "default" => &["default", "small"],
        _ => &["small"],
    };
    if available.is_empty() {
        return base.iter().map(|s| (*s).to_owned()).collect();
    }
    let filtered: Vec<String> = base
        .iter()
        .filter(|m| available.iter().any(|a| a == *m))
        .map(|s| (*s).to_owned())
        .collect();
    if filtered.is_empty() {
        vec!["small".to_owned()]
    } else {
        filtered
    }
}

pub(crate) fn effective_session_machine<'a>(
    session: &'a BoatSessionState,
    record: &'a BoatSandboxRecord,
    cfg: &'a BoatConfig,
) -> &'a str {
    record
        .machine_type
        .as_deref()
        .filter(|s| !s.is_empty())
        .or_else(|| (!session.machine_type.is_empty()).then_some(session.machine_type.as_str()))
        .unwrap_or(cfg.machine_type.as_str())
}

pub(crate) fn active_machine_type<'a>(session: &'a BoatSessionState, cfg: &'a BoatConfig) -> &'a str {
    if session.machine_type.is_empty() {
        cfg.machine_type.as_str()
    } else {
        session.machine_type.as_str()
    }
}

pub(crate) fn update_available_types(cfg: &mut BoatConfig, limits: &BoatLimitsRes) -> bool {
    let unlocked: Vec<String> = limits
        .machine_types
        .iter()
        .filter(|m| m.available && !m.machine_type.is_empty())
        .map(|m| m.machine_type.clone())
        .collect();
    if unlocked.is_empty() || cfg.available_machine_types == unlocked {
        return false;
    }
    cfg.available_machine_types = unlocked;
    true
}

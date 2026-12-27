use nacho_boat_client::http::is_stopping_conflict_error;
use nacho_boat_client::ownership::Scope;
use serde_json::json;

use nacho_contracts::exec::ComputeTier;

use crate::client::{self, BoatConfig, BoatLimitsRes, BoatSandboxRecord};
use crate::host::{Host, HostError};
use crate::hydrate::BoatSessionState;
use crate::lease::{self, LeasePolicy};
use crate::manifest::{CONFIG_KEY, NAMESPACE, SESSIONS_NAMESPACE};
use crate::{session, store};

const HOT_SESSION_TRUST_MS: u64 = 25_000;
const HOT_LEASE_SAFETY_MARGIN_MS: u64 = 30_000;

pub(crate) struct SessionReadyReq<'a> {
    pub session_id: &'a str,
    pub compute_tier: Option<ComputeTier>,
    pub policy: &'a LeasePolicy,
    pub op_ttl_secs: u64,
}

pub(crate) struct ReadySession {
    pub state: BoatSessionState,
    pub record: BoatSandboxRecord,
}

struct TierIntent {
    requested: Option<ComputeTier>,
    candidates: Vec<String>,
}

pub(crate) async fn try_hot_session<H: Host>(
    host: &H,
    cfg: &BoatConfig,
    req: &SessionReadyReq<'_>,
) -> Result<Option<BoatSessionState>, HostError> {
    let Some(existing) =
        store::get::<BoatSessionState, _>(host, SESSIONS_NAMESPACE, req.session_id).await?
    else {
        return Ok(None);
    };
    if existing.generation != cfg.generation || existing.sandbox_id.is_empty() {
        return Ok(None);
    }
    let Some(deadline_ms) = existing.archive_after_ms else {
        return Ok(None);
    };
    let now_ms = lease::now_epoch_ms();
    let trust_window = HOT_SESSION_TRUST_MS.min(req.policy.renew_interval_ms);
    if existing.verified_at_ms == 0
        || now_ms.saturating_sub(existing.verified_at_ms) >= trust_window
    {
        return Ok(None);
    }
    let min_remaining = (req.op_ttl_secs.saturating_mul(1_000).saturating_mul(3) / 4).max(
        req.policy
            .renew_interval_ms
            .saturating_add(HOT_LEASE_SAFETY_MARGIN_MS),
    );
    if deadline_ms <= now_ms || deadline_ms.saturating_sub(now_ms) < min_remaining {
        return Ok(None);
    }
    let desired = tier_to_machine(req.compute_tier, &cfg.machine_type);
    let candidates = candidate_machines(desired, &cfg.available_machine_types);
    let target = candidates.first().map_or("small", String::as_str);
    let current = active_machine_type(&existing, cfg);
    if req.compute_tier.is_some() && machine_rank(target) > machine_rank(current) {
        return Ok(None);
    }
    Ok(Some(existing))
}

pub(crate) async fn ensure_existing_session_ready<H: Host>(
    host: &H,
    cfg: &mut BoatConfig,
    req: &SessionReadyReq<'_>,
) -> Result<ReadySession, HostError> {
    let existing = store::get::<BoatSessionState, _>(host, SESSIONS_NAMESPACE, req.session_id)
        .await?
        .ok_or_else(|| HostError::new("boat_missing", "Workspace session unavailable"))?;
    if existing.generation != cfg.generation {
        return Err(HostError::new(
            "boat_ownership",
            "Workspace generation mismatch",
        ));
    }
    let desired = tier_to_machine(req.compute_tier, &cfg.machine_type);
    let intent = TierIntent {
        requested: req.compute_tier,
        candidates: candidate_machines(desired, &cfg.available_machine_types),
    };
    let scope = Scope::new(host, cfg, Some(req.session_id)).await?;
    let record = scope
        .inspect(host, cfg, &existing.sandbox_id)
        .await?
        .ok_or_else(|| HostError::new("boat_missing", "Workspace VM unavailable"))?;
    reuse_or_resize_session(host, cfg, existing, req, (&record, &intent)).await
}

pub(crate) async fn ensure_session_ready<H: Host>(
    host: &H,
    cfg: &mut BoatConfig,
    req: &SessionReadyReq<'_>,
) -> Result<ReadySession, HostError> {
    let existing =
        store::get::<BoatSessionState, _>(host, SESSIONS_NAMESPACE, req.session_id).await?;
    if existing
        .as_ref()
        .is_some_and(|session| session.generation != cfg.generation)
    {
        return Err(HostError::new(
            "boat_ownership",
            "Workspace generation mismatch",
        ));
    }
    let desired = tier_to_machine(req.compute_tier, &cfg.machine_type);
    let intent = TierIntent {
        requested: existing.as_ref().and(req.compute_tier),
        candidates: candidate_machines(desired, &cfg.available_machine_types),
    };
    let cached = existing.as_ref().map(|state| state.sandbox_id.as_str());
    let (record, resolved) =
        acquire_with_fallback(host, cfg, req, cached, &intent.candidates).await?;
    let state = if let Some(state) = existing {
        state
    } else {
        let target = intent.candidates.first().map_or("small", String::as_str);
        record_fallback_cap(host, cfg, target, &resolved).await;
        let state = BoatSessionState {
            sandbox_id: record.id.clone(),
            generation: cfg.generation,
            machine_type: resolved,
            ..BoatSessionState::default()
        };
        session::initialize(host, req.session_id, state).await?
    };
    reuse_or_resize_session(host, cfg, state, req, (&record, &intent)).await
}

fn resume_candidates_with_current(candidates: &[String], current: &str) -> Vec<String> {
    let mut list = candidates.to_vec();
    if !list.iter().any(|item| item == current) {
        list.push(current.to_owned());
    }
    list
}

async fn try_abort_stopping_resume<H: Host>(
    host: &H,
    cfg: &mut BoatConfig,
    existing: &BoatSessionState,
    req: &SessionReadyReq<'_>,
    ctx: (&BoatSandboxRecord, &TierIntent),
) -> Result<Option<ReadySession>, HostError> {
    let (record, intent) = ctx;
    let current = effective_session_machine(existing, record, cfg).to_owned();
    let target = intent.candidates.first().map_or("small", String::as_str);
    if intent.requested.is_some() && machine_rank(target) > machine_rank(&current) {
        return Ok(None);
    }
    let resume_candidates = resume_candidates_with_current(&intent.candidates, &current);
    match resume_and_save_session(
        host,
        cfg,
        existing.clone(),
        req,
        (&resume_candidates, target, record),
    )
    .await
    {
        Ok(session) => Ok(Some(session)),
        Err(err) if is_stopping_conflict_error(&err) => Ok(None),
        Err(err) => Err(err),
    }
}

async fn reuse_or_resize_session<H: Host>(
    host: &H,
    cfg: &mut BoatConfig,
    existing: BoatSessionState,
    req: &SessionReadyReq<'_>,
    ctx: (&BoatSandboxRecord, &TierIntent),
) -> Result<ReadySession, HostError> {
    let (initial_record, intent) = ctx;
    if lease::is_stopping_state(&initial_record.state)
        && let Some(resumed) = try_abort_stopping_resume(host, cfg, &existing, req, ctx).await?
    {
        return Ok(resumed);
    }
    let settled;
    let record = if lease::is_stopping_state(&initial_record.state) {
        settled = lease::wait_for_vm_stopped(host, cfg, initial_record, req.policy).await?;
        &settled
    } else {
        initial_record
    };
    let current = effective_session_machine(&existing, record, cfg).to_owned();
    let target = intent.candidates.first().map_or("small", String::as_str);
    if client::is_active_state(&record.state) || client::is_waking_state(&record.state) {
        if intent.requested.is_some()
            && machine_rank(target) > machine_rank(&current)
            && stop_before_resize(host, cfg, req, &existing, record).await?
        {
            return resume_and_save_session(
                host,
                cfg,
                existing,
                req,
                (&intent.candidates, target, record),
            )
            .await;
        }
        return reuse_active_session(host, cfg, req, existing, record).await;
    }
    if lease::is_stopped_state(&record.state) {
        let resume_candidates = resume_candidates_with_current(&intent.candidates, &current);
        return resume_and_save_session(
            host,
            cfg,
            existing,
            req,
            (&resume_candidates, target, record),
        )
        .await;
    }
    Err(HostError::new(
        "boat_vm_not_ready",
        "Workspace cannot be acquired",
    ))
}

async fn reuse_active_session<H: Host>(
    host: &H,
    cfg: &BoatConfig,
    req: &SessionReadyReq<'_>,
    mut existing: BoatSessionState,
    record: &BoatSandboxRecord,
) -> Result<ReadySession, HostError> {
    let ready = if client::is_waking_state(&record.state) {
        lease::wait_for_vm_ready(host, cfg, record, req.policy).await?
    } else {
        record.clone()
    };
    let current = effective_session_machine(&existing, &ready, cfg).to_owned();
    if existing.machine_type != current {
        existing = session::update(host, req.session_id, &existing, |state| {
            state.machine_type.clone_from(&current);
            Ok(())
        })
        .await?;
    }
    Ok(ReadySession {
        state: existing,
        record: ready,
    })
}

async fn stop_before_resize<H: Host>(
    host: &H,
    cfg: &BoatConfig,
    req: &SessionReadyReq<'_>,
    existing: &BoatSessionState,
    record: &BoatSandboxRecord,
) -> Result<bool, HostError> {
    let stopped = match client::stop_sandbox(host, cfg, &record.id).await {
        Err(error) if error.message.contains("VM is in use") => return Ok(false),
        other => other?,
    };
    let _ = session::invalidate(host, req.session_id, existing).await;
    if stopped.is_some_and(|rec| lease::is_stopping_state(&rec.state)) {
        let _ = lease::wait_for_vm_stopped(host, cfg, record, req.policy).await?;
    }
    Ok(true)
}

async fn resume_and_save_session<H: Host>(
    host: &H,
    cfg: &mut BoatConfig,
    existing: BoatSessionState,
    req: &SessionReadyReq<'_>,
    plan: (&[String], &str, &BoatSandboxRecord),
) -> Result<ReadySession, HostError> {
    let (candidates, target, record) = plan;
    let (resolved, resumed) =
        resume_with_fallback(host, cfg, &existing.sandbox_id, candidates, req.op_ttl_secs).await?;
    let ready = match resumed {
        Some(mut rec) if client::is_active_state(&rec.state) => {
            rec.labels = record.labels.clone();
            rec
        }
        _ => lease::wait_for_vm_ready(host, cfg, record, req.policy).await?,
    };
    record_fallback_cap(host, cfg, target, &resolved).await;
    let existing = session::update(host, req.session_id, &existing, |state| {
        state.machine_type.clone_from(&resolved);
        state.helper_signature.clear();
        state.gh_bridge_revision.clear();
        state.verified_at_ms = 0;
        state.archive_after_ms = None;
        Ok(())
    })
    .await?;
    Ok(ReadySession {
        state: existing,
        record: ready,
    })
}

async fn acquire_with_fallback<H: Host>(
    host: &H,
    cfg: &BoatConfig,
    req: &SessionReadyReq<'_>,
    cached: Option<&str>,
    candidates: &[String],
) -> Result<(BoatSandboxRecord, String), HostError> {
    let scope = Scope::new(host, cfg, Some(req.session_id)).await?;
    let mut last_err = None;
    for (idx, machine) in candidates.iter().enumerate() {
        let body = json!({"type":machine,"ttlSeconds":req.op_ttl_secs});
        match scope.acquire(host, cfg, cached, body).await {
            Ok(rec) => {
                let actual = rec.machine_type.clone().unwrap_or_else(|| machine.clone());
                return Ok((rec, actual));
            }
            Err(err) if idx + 1 < candidates.len() && err.code == "boat_create_rejected" => {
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
    ttl_seconds: u64,
) -> Result<(String, Option<BoatSandboxRecord>), HostError> {
    let mut last_err = None;
    for (idx, machine) in candidates.iter().enumerate() {
        match client::resume_sandbox(host, cfg, sandbox_id, machine, ttl_seconds).await {
            Ok(rec) => return Ok((machine.clone(), rec)),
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
        || (err.message.contains("HTTP 409") && err.message.contains("does not fit"))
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
        _ => &["small", "default", "large"],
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

pub(crate) fn active_machine_type<'a>(
    session: &'a BoatSessionState,
    cfg: &'a BoatConfig,
) -> &'a str {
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

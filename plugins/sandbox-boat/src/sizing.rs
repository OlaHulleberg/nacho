use nacho_boat_client::ownership::Scope;
use serde_json::json;

use nacho_contracts::exec::ComputeTier;

use crate::client::{self, BoatConfig, BoatLimitsRes, BoatSandboxRecord};
use crate::host::{Host, HostError};
use crate::hydrate::BoatSessionState;
use crate::lease::{self, LeasePolicy};
use crate::manifest::{CONFIG_KEY, NAMESPACE, SESSIONS_NAMESPACE};
use crate::{session, store};

pub(crate) struct EnsureRunningReq<'a> {
    pub session_id: &'a str,
    pub compute_tier: Option<ComputeTier>,
    pub allow_create: bool,
}

pub(crate) async fn ensure_running<H: Host>(
    host: &H,
    cfg: &mut BoatConfig,
    input: &EnsureRunningReq<'_>,
) -> Result<(BoatSessionState, lease::LeaseGrant), HostError> {
    let policy = LeasePolicy::from_config(cfg);
    let op_ttl_secs = policy.active_ttl_secs(cfg.ttl_seconds.max(lease::DEFAULT_IDLE_TTL_SECS));
    let req = SessionReadyReq {
        session_id: input.session_id,
        compute_tier: input.compute_tier,
        policy: &policy,
        op_ttl_secs,
    };
    if let Some(session) =
        store::get::<BoatSessionState, _>(host, SESSIONS_NAMESPACE, input.session_id).await?
        && let Some(grant) = recent_grant(cfg, &req, &session)
    {
        return Ok((session, grant));
    }
    let ready = match ensure_session_ready(host, cfg, &req, input.allow_create).await {
        Err(e) if input.allow_create && e.code == "boat_vm_stopping_timeout" => {
            replace_archiving(host, cfg, &req).await?
        }
        other => other?,
    };
    let grant = lease::ensure_active_lease(
        host,
        cfg,
        &lease::EnsureLeaseReq {
            sandbox_id: &ready.state.sandbox_id,
            record: &ready.record,
            op_ttl_secs,
            force_extend: false,
        },
    )
    .await?;
    session::verify(host, input.session_id, &ready.state, &grant).await?;
    Ok((ready.state, grant))
}

fn recent_grant(
    cfg: &BoatConfig,
    req: &SessionReadyReq<'_>,
    session: &BoatSessionState,
) -> Option<lease::LeaseGrant> {
    let now = lease::now_epoch_ms();
    let deadline = session.archive_after_ms?;
    let remaining = deadline.saturating_sub(now);
    if session.generation != cfg.generation
        || session.sandbox_id.is_empty()
        || session.planned_resize.is_some()
        || now.saturating_sub(session.verified_at_ms) >= 25_000.min(req.policy.renew_interval_ms)
        || remaining
            < req
                .op_ttl_secs
                .saturating_mul(750)
                .max(req.policy.renew_interval_ms + 30_000)
        || req
            .compute_tier
            .is_some_and(|tier| needs_resize(session, tier, cfg))
    {
        return None;
    }
    Some(lease::LeaseGrant {
        archive_after: None,
        archive_after_ms: Some(deadline),
        granted_window_ms: remaining,
        effective_deadline_ms: deadline,
    })
}

fn replaceable(old: &BoatSessionState, cfg: &BoatConfig) -> bool {
    !old.workspace_v2_ready && old.generation == cfg.generation && !old.sandbox_id.is_empty()
}

#[cfg(test)]
#[test]
fn replacement_requires_detached_current_generation() -> serde_json::Result<()> {
    let cfg: BoatConfig = serde_json::from_value(json!({}))?;
    let mut old = BoatSessionState {
        sandbox_id: "vm".into(),
        generation: cfg.generation,
        ..Default::default()
    };
    assert!(replaceable(&old, &cfg));
    old.workspace_v2_ready = true;
    assert!(!replaceable(&old, &cfg));
    old.workspace_v2_ready = false;
    old.generation += 1;
    assert!(!replaceable(&old, &cfg));
    Ok(())
}

async fn replace_archiving<H: Host>(
    host: &H,
    cfg: &mut BoatConfig,
    req: &SessionReadyReq<'_>,
) -> Result<ReadySession, HostError> {
    let old = store::get::<BoatSessionState, _>(host, SESSIONS_NAMESPACE, req.session_id)
        .await?
        .ok_or_else(|| HostError::new("boat_missing", "Missing VM"))?;
    let scope = Scope::new(host, cfg, Some(req.session_id)).await?;
    if !replaceable(&old, cfg) {
        return Err(HostError::new(
            "boat_ownership",
            "Cannot replace an attached or stale workspace",
        ));
    }
    scope.discard(host, cfg, &old.sandbox_id).await?;
    let cleared = session::replace_vm(host, req.session_id, &old, "", "").await?;
    let candidates = candidate_machines(
        tier_to_machine(req.compute_tier, &cfg.machine_type),
        &cfg.available_machine_types,
    );
    let (record, machine) = acquire_with_fallback(host, cfg, req, None, &candidates).await?;
    let state = session::replace_vm(host, req.session_id, &cleared, &record.id, &machine).await?;
    reuse_active_session(host, cfg, req, state, &record).await
}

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

async fn ensure_session_ready<H: Host>(
    host: &H,
    cfg: &mut BoatConfig,
    req: &SessionReadyReq<'_>,
    allow_create: bool,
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
    if existing.as_ref().is_none_or(|s| s.sandbox_id.is_empty()) && !allow_create {
        return Err(HostError::new(
            "boat_missing",
            "Workspace session unavailable",
        ));
    }
    let desired = tier_to_machine(req.compute_tier, &cfg.machine_type);
    let intent = TierIntent {
        requested: existing.as_ref().and(req.compute_tier),
        candidates: candidate_machines(desired, &cfg.available_machine_types),
    };
    let cached = existing
        .as_ref()
        .map(|state| state.sandbox_id.as_str())
        .filter(|id| !id.is_empty());
    let (record, resolved) =
        acquire_with_fallback(host, cfg, req, cached, &intent.candidates).await?;
    let state = if let Some(state) = existing {
        if state.sandbox_id.is_empty() {
            session::replace_vm(host, req.session_id, &state, &record.id, &resolved).await?
        } else {
            state
        }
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

async fn reuse_or_resize_session<H: Host>(
    host: &H,
    cfg: &mut BoatConfig,
    existing: BoatSessionState,
    req: &SessionReadyReq<'_>,
    ctx: (&BoatSandboxRecord, &TierIntent),
) -> Result<ReadySession, HostError> {
    let (initial_record, intent) = ctx;
    let settled;
    let record = if lease::is_stopping_state(&initial_record.state) {
        settled = if existing.planned_resize.is_some() {
            lease::wait_for_planned_stop(host, cfg, initial_record, req.policy).await?
        } else {
            lease::wait_for_vm_stopped(host, cfg, initial_record, req.policy).await?
        };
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
    if !client::is_active_state(&ready.state) {
        return Err(HostError::new("boat_vm_not_ready", "Boat VM not running"));
    }
    let current = effective_session_machine(&existing, &ready, cfg).to_owned();
    if existing.machine_type != current || existing.planned_resize.is_some() {
        existing = session::update(host, req.session_id, &existing, |state| {
            state.planned_resize = None;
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
    session::update(host, req.session_id, existing, |state| {
        if state.workspace_v2_ready || state.owner_epoch != existing.owner_epoch {
            return Err(HostError::new(
                "boat_ownership",
                "Workspace changed during resize",
            ));
        }
        state.planned_resize = Some(tier_to_machine(req.compute_tier, &cfg.machine_type).into());
        state.verified_at_ms = 0;
        Ok(())
    })
    .await?;
    let stopped = match client::stop_sandbox(host, cfg, &record.id).await {
        Err(error) => {
            session::update(host, req.session_id, existing, |s| {
                s.planned_resize = None;
                Ok(())
            })
            .await?;
            if nacho_boat_client::http::is_vm_in_use_error(&error) {
                return Ok(false);
            }
            return Err(error);
        }
        Ok(value) => value,
    };
    let _ = session::invalidate(host, req.session_id, existing).await;
    if stopped.is_some_and(|rec| lease::is_stopping_state(&rec.state)) {
        let _ = lease::wait_for_planned_stop(host, cfg, record, req.policy).await?;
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
        state.planned_resize = None;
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

pub(crate) fn needs_resize(state: &BoatSessionState, tier: ComputeTier, cfg: &BoatConfig) -> bool {
    let choices = candidate_machines(
        tier_to_machine(Some(tier), &cfg.machine_type),
        &cfg.available_machine_types,
    );
    choices
        .first()
        .is_some_and(|target| machine_rank(target) > machine_rank(active_machine_type(state, cfg)))
}

fn is_tier_fallback_error(err: &HostError) -> bool {
    matches!(
        err.code.as_str(),
        "boat_tier_rejected" | "boat_invalid_request" | "sandbox_unconfigured"
    )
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

use std::collections::BTreeMap;

use nacho_contracts::sandbox::SandboxExecReq;
use serde::{Deserialize, Serialize};

use crate::bootstrap::{self, BootstrapInputs};
use crate::client::BoatConfig;
use crate::host::{Host, HostError};
use crate::hydrate::{self, BoatSessionState};
use crate::manifest::SESSIONS_NAMESPACE;
use crate::{lease, session, store};

const STAGING_TIMEOUT_MS: u64 = 120_000;
const APPLY_GRACE_MS: u64 = 10_000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Phase {
    Preparing {
        since_ms: u64,
    },
    Applying {
        since_ms: u64,
        revision: String,
        inputs: BTreeMap<String, String>,
        hydration_signature: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct DivergedBaseline {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vm_revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_revision: Option<String>,
}

fn superseded() -> HostError {
    HostError::new("boat_busy", "Workspace sync superseded; retry the command")
}

pub(crate) async fn acquire(
    host: &impl Host,
    cfg: &BoatConfig,
    id: &str,
    bound: &BoatSessionState,
) -> Result<BoatSessionState, HostError> {
    for attempt in 0..300 {
        let (raw, mut state) = session::load(host, id, bound).await?;
        let now = lease::now_epoch_ms();
        match &state.sync {
            None => {}
            Some(Phase::Preparing { since_ms })
                if now.saturating_sub(*since_ms) >= STAGING_TIMEOUT_MS => {}
            Some(Phase::Applying {
                since_ms, revision, ..
            }) if now.saturating_sub(*since_ms) >= APPLY_GRACE_MS => {
                reconcile(host, cfg, id, &state, revision).await?;
                continue;
            }
            Some(_) => {
                lease::sleep_ms(lease::poll_backoff_ms(100, attempt)).await;
                continue;
            }
        }
        state.sync_epoch = state.sync_epoch.checked_add(1).ok_or_else(superseded)?;
        state.sync = Some(Phase::Preparing { since_ms: now });
        if store::compare_put(host, SESSIONS_NAMESPACE, id, Some(raw), &state).await? {
            return Ok(state);
        }
    }
    Err(HostError::new(
        "boat_busy",
        "Workspace sync still in progress",
    ))
}

async fn reconcile(
    host: &impl Host,
    cfg: &BoatConfig,
    id: &str,
    bound: &BoatSessionState,
    revision: &str,
) -> Result<(), HostError> {
    if revision.len() != 64 || !revision.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(HostError::new("boat_workspace", "Invalid pending revision"));
    }
    let raw = hydrate::workspace_command(
        host,
        cfg,
        &bound.sandbox_id,
        &format!("reconcile{}", bound.staging_key(revision)),
        &BTreeMap::new(),
    )
    .await?;
    let actual: Option<String> = serde_json::from_str(&raw)
        .map_err(|_| HostError::new("boat_workspace", "Incomplete baseline response"))?;
    settle(host, id, bound, actual.as_deref()).await
}

pub(crate) fn prefix(revision: Option<&str>) -> &str {
    revision
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .map_or("unknown", |s| &s[..12])
}

pub(crate) fn unrecognized_baseline_error(
    state: &BoatSessionState,
    diverged: &DivergedBaseline,
) -> HostError {
    HostError::new(
        "boat_workspace",
        format!(
            "Unrecognized workspace baseline (generation {}, stored {}, pending {}, VM {}). Use inspect_workspace to inspect VM changes and reconcile_workspace to recover.",
            state.generation,
            prefix(state.revision.as_deref()),
            prefix(diverged.pending_revision.as_deref()),
            prefix(diverged.vm_revision.as_deref()),
        ),
    )
}

async fn settle(
    host: &impl Host,
    id: &str,
    bound: &BoatSessionState,
    actual: Option<&str>,
) -> Result<(), HostError> {
    session::update(host, id, bound, |state| {
        if state.sync_epoch != bound.sync_epoch {
            return Ok(());
        }
        let Some(Phase::Applying {
            revision,
            inputs,
            hydration_signature,
            ..
        }) = state.sync.take()
        else {
            return Ok(());
        };
        if actual == Some(&revision) {
            state.hydrated = true;
            state.revision = Some(revision);
            state.inputs = inputs;
            state.hydration_signature = hydration_signature;
            state.diverged_baseline = None;
        } else if actual == state.revision.as_deref() {
            state.diverged_baseline = None;
        } else {
            state.sync_epoch = state.sync_epoch.checked_add(1).ok_or_else(superseded)?;
            state.diverged_baseline = Some(DivergedBaseline {
                vm_revision: actual.map(str::to_owned),
                pending_revision: Some(revision),
            });
        }
        Ok(())
    })
    .await?;
    Ok(())
}

pub(crate) async fn release_preparing(host: &impl Host, id: &str, state: &BoatSessionState) {
    let _ = session::update(host, id, state, |current| {
        if current.sync_epoch == state.sync_epoch && current.sync == state.sync {
            current.sync = None;
        }
        Ok(())
    })
    .await;
}

pub(crate) async fn commit_phase(
    host: &impl Host,
    id: &str,
    state: &BoatSessionState,
    target: Option<&String>,
) -> Result<(), HostError> {
    session::update(host, id, state, |current| {
        if current.sync_epoch != state.sync_epoch || current.sync != state.sync {
            return Err(superseded());
        }
        current.helper_version.clone_from(&state.helper_version);
        current.helper_signature.clone_from(&state.helper_signature);
        current
            .gh_bridge_revision
            .clone_from(&state.gh_bridge_revision);
        current.sync = target.map(|revision| Phase::Applying {
            since_ms: lease::now_epoch_ms(),
            revision: revision.clone(),
            inputs: state.inputs.clone(),
            hydration_signature: state.hydration_signature.clone(),
        });
        Ok(())
    })
    .await?;
    Ok(())
}

async fn stage(
    host: &impl Host,
    cfg: &BoatConfig,
    state: &mut BoatSessionState,
    req: &SandboxExecReq,
    bootstrap: &BootstrapInputs<'_>,
) -> Result<(), HostError> {
    bootstrap::install_if_needed(host, cfg, bootstrap, state).await?;
    hydrate::stage_workspace(host, cfg, state, &req.exec, &req.pending_deletes).await
}

pub(crate) async fn apply(
    host: &impl Host,
    cfg: &BoatConfig,
    state: &BoatSessionState,
    target: (&str, &str),
    env: &BTreeMap<String, String>,
) -> Result<(), HostError> {
    let (id, revision) = target;
    let operation = state.staging_key(revision);
    if let Err(err) =
        hydrate::workspace_command(host, cfg, &state.sandbox_id, &operation, env).await
    {
        let _ = session::update(host, id, state, |current| {
            if current.sync_epoch == state.sync_epoch
                && let Some(Phase::Applying { since_ms, .. }) = &mut current.sync
            {
                *since_ms = 0;
            }
            Ok(())
        })
        .await;
        return Err(err);
    }
    settle(host, id, state, Some(revision)).await
}

pub(crate) async fn prepare(
    host: &impl Host,
    cfg: &BoatConfig,
    state: &mut BoatSessionState,
    req: &SandboxExecReq,
    bootstrap: &BootstrapInputs<'_>,
) -> Result<(), HostError> {
    let id = &req.exec.session_id;
    *state = acquire(host, cfg, id, state).await?;
    let previous = state.revision.clone();
    if let Err(err) = stage(host, cfg, state, req, bootstrap).await {
        release_preparing(host, id, state).await;
        return Err(err);
    }
    let target = state
        .revision
        .as_ref()
        .filter(|_| state.revision != previous);
    if target.is_none()
        && let Some(diverged) = state.diverged_baseline.clone()
    {
        release_preparing(host, id, state).await;
        return Err(unrecognized_baseline_error(state, &diverged));
    }
    commit_phase(host, id, state, target).await?;
    if let Some(revision) = target {
        apply(host, cfg, state, (id, revision), bootstrap.env).await?;
    }
    state.sync = None;
    state.diverged_baseline = None;
    Ok(())
}

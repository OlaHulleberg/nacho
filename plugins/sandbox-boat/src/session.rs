use serde_json::Value;

use crate::host::{Host, HostError, decode};
use crate::hydrate::BoatSessionState;
use crate::manifest::SESSIONS_NAMESPACE;
use crate::{lease, store};

pub(crate) async fn load(
    host: &impl Host,
    id: &str,
    bound: &BoatSessionState,
) -> Result<(Value, BoatSessionState), HostError> {
    let raw = store::get::<Value, _>(host, SESSIONS_NAMESPACE, id)
        .await?
        .ok_or_else(|| HostError::new("boat_missing", "Workspace session unavailable"))?;
    let current: BoatSessionState = decode(raw.clone())?;
    if current.sandbox_id != bound.sandbox_id || current.generation != bound.generation {
        return Err(HostError::new(
            "boat_ownership",
            "Workspace binding changed",
        ));
    }
    Ok((raw, current))
}

pub(crate) async fn initialize(
    host: &impl Host,
    id: &str,
    state: BoatSessionState,
) -> Result<BoatSessionState, HostError> {
    if store::compare_put(host, SESSIONS_NAMESPACE, id, None, &state).await? {
        return Ok(state);
    }
    Ok(load(host, id, &state).await?.1)
}

pub(crate) async fn update(
    host: &impl Host,
    id: &str,
    bound: &BoatSessionState,
    change: impl Fn(&mut BoatSessionState) -> Result<(), HostError>,
) -> Result<BoatSessionState, HostError> {
    loop {
        let (raw, mut state) = load(host, id, bound).await?;
        let original = state.clone();
        change(&mut state)?;
        if state == original
            || store::compare_put(host, SESSIONS_NAMESPACE, id, Some(raw), &state).await?
        {
            return Ok(state);
        }
    }
}

pub(crate) async fn replace_vm(
    host: &impl Host,
    id: &str,
    bound: &BoatSessionState,
    vm: &str,
    machine: &str,
) -> Result<BoatSessionState, HostError> {
    update(host, id, bound, |state| {
        if state.workspace_v2_ready || state.owner_epoch != bound.owner_epoch {
            return Err(HostError::new(
                "boat_ownership",
                "Workspace changed during replacement",
            ));
        }
        *state = BoatSessionState {
            sandbox_id: vm.to_owned(),
            machine_type: machine.to_owned(),
            generation: bound.generation,
            ..Default::default()
        };
        Ok(())
    })
    .await
}

pub(crate) async fn verify(
    host: &impl Host,
    id: &str,
    bound: &BoatSessionState,
    grant: &lease::LeaseGrant,
) -> Result<(), HostError> {
    let now = lease::now_epoch_ms();
    update(host, id, bound, |state| {
        if state.verified_at_ms == bound.verified_at_ms
            && state.archive_after_ms == bound.archive_after_ms
        {
            state.verified_at_ms = now;
            state.archive_after_ms = grant.archive_after_ms;
        }
        Ok(())
    })
    .await?;
    Ok(())
}

pub(crate) async fn invalidate(
    host: &impl Host,
    id: &str,
    bound: &BoatSessionState,
) -> Result<(), HostError> {
    update(host, id, bound, |state| {
        state.helper_signature.clear();
        state.gh_bridge_revision.clear();
        state.verified_at_ms = 0;
        state.archive_after_ms = None;
        Ok(())
    })
    .await?;
    Ok(())
}

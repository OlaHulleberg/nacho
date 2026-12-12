mod inventory;
pub(crate) mod store;
mod workspace;
use crate::{
    Connection,
    host::{Host, HostError, decode},
    http::{BoatCall, DEFAULT_BOAT_TIMEOUT_MS, send_with_confirmation},
    lease::now_epoch_ms,
    ownership::{Scope, digest, matches_scope},
};
use inventory::{Class, Resource, observe};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
pub use workspace::{Operation, Outcome, clean};

fn invalid() -> HostError {
    HostError::new(
        "boat_lifecycle",
        "Incomplete or changed Boat lifecycle evidence",
    )
}

pub async fn stopped_version<H: Host>(
    host: &H,
    cfg: &Connection,
    session: &str,
    id: &str,
) -> Result<String, HostError> {
    let scope = Scope::new(host, cfg, Some(session)).await?;
    let row = inventory::inspect(host, cfg, id).await?;
    if !matches_scope(&row, cfg, scope.labels()) {
        return Err(invalid());
    }
    inventory::stopped_version(&row)
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Policy {
    enabled: bool,
    grace_ms: Option<u64>,
}

#[derive(Default, Serialize, Deserialize)]
struct History {
    revision: u64,
    candidates: BTreeMap<String, u64>,
}

fn mark(
    history: &mut History,
    prior: &History,
    item: &mut Resource,
    now: u64,
    grace: u64,
) -> Result<bool, HostError> {
    if item.classification != Class::OwnedDisposable {
        return Ok(false);
    }
    let (key, proof) = item.proof.as_ref().ok_or_else(invalid)?;
    let identity = format!("{key}:{}:{}", item.id, proof.revision);
    let first = prior
        .candidates
        .get(&identity)
        .copied()
        .filter(|t| *t <= now)
        .unwrap_or(now);
    history.candidates.insert(identity, first);
    item.first_seen_ms = Some(first);
    Ok(now - first >= grace)
}

async fn remove<H: Host>(host: &H, cfg: &Connection, item: &Resource) -> Result<(), HostError> {
    let (key, proof) = item.proof.as_ref().ok_or_else(invalid)?;
    let mut deleting = proof.clone();
    deleting.state = workspace::State::Deleting;
    if !store::swap(host, key, Some(proof), &deleting).await? {
        return Err(invalid());
    }
    if let Err(error) = inventory::confirm(host, cfg, &item.id, proof).await {
        store::swap(host, key, Some(&deleting), proof).await?;
        return Err(error);
    }
    let id = &item.id;
    let response = send_with_confirmation(
        host,
        cfg,
        BoatCall {
            method: "DELETE",
            path: &format!("/sandboxes/{id}"),
            body: None,
            idem_key: None,
            timeout_ms: Some(DEFAULT_BOAT_TIMEOUT_MS),
        },
        Some(id),
    )
    .await?;
    if !(200..300).contains(&response.status) {
        return Err(invalid());
    }
    let result: Value = serde_json::from_str(&response.body).map_err(|_| invalid())?;
    if result["ok"] != true || result["operation"]["targetId"] != *id {
        return Err(invalid());
    }
    Ok(())
}

pub async fn scan<H: Host>(host: &H, cfg: &Connection, input: Value) -> Result<Value, HostError> {
    let policy: Policy = if input.is_null() {
        Policy::default()
    } else {
        decode(input)?
    };
    let grace = policy.grace_ms.unwrap_or(86_400_000);
    if grace == 0 {
        return Err(invalid());
    }
    let (key, empty, prior) = begin(host, cfg).await?;
    let mut rows = observe(host, cfg).await?;
    let now = now_epoch_ms();
    if now == 0 {
        return Err(invalid());
    }
    let mut next = History {
        revision: empty.revision.checked_add(1).ok_or_else(invalid)?,
        ..Default::default()
    };
    let mut requested = Vec::new();
    for item in &mut rows {
        if !mark(&mut next, &prior, item, now, grace)? || !policy.enabled {
            continue;
        }
        let fresh = observe(host, cfg).await?;
        let verified = fresh
            .iter()
            .find(|r| r.kind == "vm" && r.id == item.id)
            .ok_or_else(invalid)?;
        if verified.classification != Class::OwnedDisposable || verified.proof != item.proof {
            return Err(invalid());
        }
        if store::read::<_, History>(host, &key)
            .await?
            .is_none_or(|current| current.revision != empty.revision)
        {
            return Err(invalid());
        }
        remove(host, cfg, verified).await?;
        requested.push(item.id.clone());
    }
    if !store::swap(host, &key, Some(&empty), &next).await? {
        return Err(invalid());
    }
    Ok(json!({
        "resources":rows,
        "deletion_requested":requested,
        "enabled":policy.enabled,
        "grace_ms":grace,
        "observed_at_ms":now
    }))
}

async fn begin<H: Host>(
    host: &H,
    cfg: &Connection,
) -> Result<(String, History, History), HostError> {
    let scope = Scope::new(host, cfg, None).await?;
    let key = format!(
        "scan:{}",
        digest(json!([cfg.api_base, scope.labels()]).to_string())
    );
    let prior: Option<History> = store::read(host, &key).await?;
    let empty = History {
        revision: prior
            .as_ref()
            .map_or(0, |h| h.revision)
            .checked_add(1)
            .ok_or_else(invalid)?,
        ..Default::default()
    };
    if !store::swap(host, &key, prior.as_ref(), &empty).await? {
        return Err(invalid());
    }
    Ok((key, empty, prior.unwrap_or_default()))
}

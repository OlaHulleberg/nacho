use super::{
    invalid, store,
    workspace::{self, Proof, State},
};
use crate::{
    Connection, backup,
    host::{Host, HostError},
    http::boat_json,
    lease::{now_epoch_ms, parse_iso_epoch_ms},
    ownership::{Scope, matches_scope, valid_id},
    pagination,
};
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Serialize, PartialEq, Eq, Debug, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub(super) enum Class {
    OwnedActive,
    OwnedDisposable,
    Dirty,
    Pinned,
    Ambiguous,
    Foreign,
}
use Class::*;

#[derive(Serialize)]
pub(super) struct Resource {
    pub kind: &'static str,
    pub id: String,
    pub classification: Class,
    pub role: Option<String>,
    pub state: Option<String>,
    pub source: Option<String>,
    pub holders: Option<u64>,
    pub first_seen_ms: Option<u64>,
    #[serde(skip)]
    pub proof: Option<(String, Proof)>,
}

fn resource(kind: &'static str, id: &str, class: Class) -> Resource {
    Resource {
        kind,
        id: id.into(),
        classification: class,
        role: None,
        state: None,
        source: None,
        holders: None,
        first_seen_ms: None,
        proof: None,
    }
}

fn foreign(cfg: &Connection, base: &Value, row: &Value) -> bool {
    let labels = &row["labels"];
    ["nacho_org", "nacho_deployment"].iter().any(|k| {
        labels[k]
            .as_str()
            .is_some_and(|s| !s.is_empty() && base[k] != s)
    }) || labels["nacho_managed"] == "false"
        || cfg.org.as_deref().is_some_and(|org| {
            ["org", "orgId", "organization", "organizationId"]
                .iter()
                .any(|k| {
                    let v = &row[k];
                    v.as_str()
                        .or_else(|| v["id"].as_str())
                        .is_some_and(|s| s != org.trim())
                })
        })
}

fn pinned(row: &Value) -> bool {
    [row, &row["labels"]].iter().any(|obj| {
        ["pinned", "backup", "nacho_pinned", "nacho_backup"]
            .iter()
            .any(|key| obj.get(key).is_some_and(|v| *v != false && *v != "false"))
    })
}

fn idle(row: &Value) -> bool {
    matches!(row["state"].as_str(), Some("stopped" | "archived"))
        && row.get("archiveAfter").is_none_or(|v| {
            v.is_null()
                || v.as_str()
                    .and_then(parse_iso_epoch_ms)
                    .is_some_and(|t| t <= now_epoch_ms())
        })
        && ["activeLeases", "leaseHolders", "activeLeaseHolders"]
            .iter()
            .all(|key| {
                row.get(key)
                    .is_none_or(|v| *v == 0 || v.as_array().is_some_and(Vec::is_empty))
            })
}

pub fn stopped_version(row: &Value) -> Result<String, HostError> {
    let stamp = row["updatedAt"]
        .as_str()
        .filter(|s| parse_iso_epoch_ms(s).is_some())
        .ok_or_else(invalid)?;
    if !matches!(row["state"].as_str(), Some("stopped" | "archived")) {
        return Err(invalid());
    }
    Ok(stamp.to_owned())
}

fn workspace_class(row: &Value, proof: &Proof, linked: bool) -> Class {
    if pinned(row) {
        return Pinned;
    }
    if proof.holders != 0
        || matches!(
            proof.state,
            State::InUse | State::Releasing | State::Deleting
        )
    {
        return OwnedActive;
    }
    if proof.state == State::Dirty
        || ["dirty", "uncollectedChanges"]
            .iter()
            .any(|k| row.get(k).is_some_and(|v| *v != false && *v != 0))
    {
        return Dirty;
    }
    if let State::Released(version) = &proof.state
        && !linked
        && idle(row)
        && row["updatedAt"] == *version
        && row["snapshotAvailable"] == false
    {
        return OwnedDisposable;
    }
    OwnedActive
}

pub(super) async fn confirm<H: Host>(
    host: &H,
    cfg: &Connection,
    id: &str,
    proof: &Proof,
) -> Result<(), HostError> {
    let scope = Scope::new(host, cfg, Some(&proof.session)).await?;
    let row = inspect(host, cfg, id).await?;
    if foreign(cfg, scope.labels(), &row)
        || !matches_scope(&row, cfg, scope.labels())
        || workspace_class(&row, proof, false) != OwnedDisposable
    {
        return Err(invalid());
    }
    Ok(())
}

async fn acp_owned<H: Host>(
    host: &H,
    cfg: &Connection,
    base: &Value,
    row: &Value,
) -> Result<bool, HostError> {
    let labels = &row["labels"];
    if labels["nacho_role"] != "acp-proxy" || labels.get("nacho_session").is_some() {
        return Ok(false);
    }
    if matches_scope(row, cfg, base) {
        return Ok(true);
    }
    let Some(name) = labels["nacho_restored_from"]
        .as_str()
        .filter(|s| valid_id(s))
    else {
        return Ok(false);
    };
    let mut restored = cfg.clone();
    restored.generation = backup::restore_generation(name)?;
    let scope = Scope::new(host, &restored, None).await?;
    Ok(matches_scope(row, cfg, scope.labels()))
}

async fn classify<H: Host>(
    host: &H,
    cfg: &Connection,
    base: &Value,
    row: &Value,
    linked: bool,
) -> Result<Resource, HostError> {
    let id = row["id"].as_str().ok_or_else(invalid)?;
    let mut item = resource("vm", id, Ambiguous);
    item.state = row["state"].as_str().map(str::to_owned);
    if foreign(cfg, base, row) {
        item.classification = Foreign;
    } else if acp_owned(host, cfg, base, row).await? {
        item.role = Some("acp-proxy".into());
        item.classification = if pinned(row) { Pinned } else { OwnedActive };
    } else if row["labels"]["nacho_role"] == "workspace"
        && let Some(claim) = row["labels"]["nacho_claim"]
            .as_str()
            .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        let key = workspace::key(cfg, claim);
        if let Some(proof) = store::read::<_, Proof>(host, &key).await?
            && proof.vm == id
            && matches_scope(
                row,
                cfg,
                Scope::new(host, cfg, Some(&proof.session)).await?.labels(),
            )
        {
            item.role = Some("workspace".into());
            item.holders = Some(proof.holders);
            item.classification = workspace_class(row, &proof, linked);
            item.proof = Some((key, proof));
        }
    }
    Ok(item)
}

pub(super) async fn inspect<H: Host>(
    host: &H,
    cfg: &Connection,
    id: &str,
) -> Result<Value, HostError> {
    if !valid_id(id) {
        return Err(invalid());
    }
    let value = boat_json(host, cfg, "GET", &format!("/sandboxes/{id}"), None).await?;
    let row = value.get("sandbox").unwrap_or(&value);
    if value.get("ok").is_some_and(|v| *v != true)
        || row["id"] != id
        || row["state"].as_str().is_none_or(str::is_empty)
    {
        return Err(invalid());
    }
    Ok(row.clone())
}

async fn saved<H: Host>(
    host: &H,
    cfg: &Connection,
    linked: &mut BTreeSet<String>,
) -> Result<Vec<Resource>, HostError> {
    let mut resources = Vec::new();
    for row in pagination::list(host, cfg, "saved-snapshots").await? {
        let name = row["name"].as_str().ok_or_else(invalid)?;
        let source = row["sourceSandboxId"]
            .as_str()
            .filter(|s| valid_id(s))
            .ok_or_else(invalid)?;
        linked.insert(source.into());
        let mut item = resource("saved_snapshot", name, Ambiguous);
        item.state = row["status"].as_str().map(str::to_owned);
        item.source = Some(source.into());
        if backup::retained(host, cfg, &row).await?.is_some() {
            item.classification = Pinned;
            item.role = Some("acp-backup".into());
        }
        resources.push(item);
    }
    Ok(resources)
}

pub(super) async fn observe<H: Host>(
    host: &H,
    cfg: &Connection,
) -> Result<Vec<Resource>, HostError> {
    let scope = Scope::new(host, cfg, None).await?;
    let mut linked = BTreeSet::new();
    let mut resources = saved(host, cfg, &mut linked).await?;
    let snapshots = pagination::list(host, cfg, "snapshots").await?;
    for row in &snapshots {
        let source = row["sandboxId"]
            .as_str()
            .filter(|s| valid_id(s))
            .ok_or_else(invalid)?;
        linked.insert(source.to_owned());
    }
    let vms = pagination::list(host, cfg, "sandboxes").await?;
    let mut claims = BTreeMap::new();
    for vm in &vms {
        if let Some(claim) = vm["labels"]["nacho_claim"].as_str() {
            *claims.entry(claim).or_insert(0usize) += 1;
        }
    }
    let mut owners = BTreeMap::new();
    for listed in &vms {
        let id = listed["id"].as_str().ok_or_else(invalid)?;
        let row = inspect(host, cfg, id).await?;
        if foreign(cfg, scope.labels(), listed) != foreign(cfg, scope.labels(), &row)
            || listed["labels"] != row["labels"]
            || listed["state"] != row["state"]
            || pinned(listed) != pinned(&row)
        {
            return Err(invalid());
        }
        let mut item = classify(host, cfg, scope.labels(), &row, linked.contains(id)).await?;
        if item.role.is_some()
            && row["labels"]["nacho_claim"]
                .as_str()
                .and_then(|claim| claims.get(claim))
                != Some(&1)
        {
            item.classification = Ambiguous;
        }
        if item.classification == OwnedDisposable
            && let Some((_, proof)) = &item.proof
            && workspace_class(listed, proof, false) != OwnedDisposable
        {
            item.classification = Ambiguous;
        }
        owners.insert(id, (item.classification, &listed["labels"]));
        resources.push(item);
    }
    append_snapshots(cfg, scope.labels(), snapshots, &owners, &mut resources)?;
    Ok(resources)
}

fn append_snapshots(
    cfg: &Connection,
    base: &Value,
    snapshots: Vec<Value>,
    owners: &BTreeMap<&str, (Class, &Value)>,
    resources: &mut Vec<Resource>,
) -> Result<(), HostError> {
    for row in snapshots {
        let source = row["sandboxId"].as_str().ok_or_else(invalid)?;
        let id = row["id"].as_str().ok_or_else(invalid)?;
        let class = match owners.get(source) {
            _ if foreign(cfg, base, &row) => Foreign,
            Some((Foreign, _)) => Foreign,
            Some((Ambiguous, _)) | None => Ambiguous,
            Some((_, labels))
                if row.get("labels").is_some() && !matches_scope(&row, cfg, labels) =>
            {
                Ambiguous
            }
            _ if pinned(&row) => Pinned,
            _ => OwnedActive,
        };
        let mut item = resource("snapshot", id, class);
        item.source = Some(source.into());
        item.state = row["status"].as_str().map(str::to_owned);
        resources.push(item);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_an_unchanged_released_workspace_without_dependencies_qualifies() {
        let stamp = "2026-04-02T01:00:00Z";
        let row = json!({"state":"stopped","updatedAt":stamp,"snapshotAvailable":false});
        let mut proof = Proof {
            session: "one".into(),
            vm: "one".into(),
            revision: 3,
            holders: 0,
            state: State::Released(stamp.into()),
        };
        assert_eq!(workspace_class(&row, &proof, false), OwnedDisposable);
        assert_eq!(workspace_class(&row, &proof, true), OwnedActive);
        for (field, value) in [
            ("snapshotAvailable", json!(true)),
            ("snapshotAvailable", Value::Null),
            ("updatedAt", json!("2026-04-03T00:00:00Z")),
            ("archiveAfter", json!("invalid")),
            ("archiveAfter", json!("2099-04-03T00:00:00Z")),
            ("activeLeases", json!(1)),
            ("leaseHolders", json!(["other"])),
            ("state", json!("running")),
            ("state", json!("idle")),
            ("pinned", json!(true)),
            ("labels", json!({"nacho_backup":"true"})),
            ("uncollectedChanges", json!(1)),
            ("dirty", json!(true)),
        ] {
            let mut changed = row.clone();
            changed[field] = value;
            assert_ne!(
                workspace_class(&changed, &proof, false),
                OwnedDisposable,
                "{field}"
            );
        }
        proof.holders = 1;
        assert_eq!(workspace_class(&row, &proof, false), OwnedActive);
        proof.holders = 0;
        for state in [
            State::Dirty,
            State::Clean,
            State::InUse,
            State::Releasing,
            State::Deleting,
        ] {
            proof.state = state;
            assert_ne!(workspace_class(&row, &proof, false), OwnedDisposable);
        }
    }
}

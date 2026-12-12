use crate::{
    Connection,
    host::{Host, HostError},
    http::boat_json,
    lifecycle::store,
    ownership::{Scope, digest, valid_id},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Backup {
    pub labels: Value,
    pub name: String,
    pub source: String,
    created_at: String,
    snapshot_id: Option<String>,
}

fn invalid() -> HostError {
    HostError::new("boat_backup", "Missing, unready or mismatched Boat backup")
}

fn key(cfg: &Connection, name: &str) -> String {
    format!(
        "backup:{}:{name}",
        digest(cfg.api_base.trim_end_matches('/'))
    )
}

pub async fn save<H: Host>(host: &H, cfg: &Connection, vm: &str) -> Result<Value, HostError> {
    let scope = Scope::new(host, cfg, None).await?;
    scope.inspect(host, cfg, vm).await?.ok_or_else(invalid)?;
    let nonce = digest(crate::random_bytes_32().ok_or_else(invalid)?);
    let name = format!(
        "nacho-acp-{}-{}",
        &scope.labels()["nacho_claim"].as_str().ok_or_else(invalid)?[..12],
        &nonce[..32]
    );
    let response = boat_json(
        host,
        cfg,
        "POST",
        "/saved-snapshots",
        Some(json!({"sandboxId":vm,"name":name})),
    )
    .await?;
    let row = &response["snapshot"];
    if response["ok"] != true
        || row["name"] != name
        || row["sourceSandboxId"] != vm
        || !matches!(row["status"].as_str(), Some("saving" | "ready"))
    {
        return Err(invalid());
    }
    let mut labels = scope.labels().clone();
    labels["nacho_backup"] = json!("true");
    labels["nacho_pinned"] = json!("true");
    labels["nacho_source_vm"] = json!(vm);
    let backup = Backup {
        labels,
        name: name.clone(),
        source: vm.into(),
        created_at: row["createdAt"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(invalid)?
            .into(),
        snapshot_id: row["snapshotId"].as_str().map(str::to_owned),
    };
    if !store::swap(host, &key(cfg, &name), None, &backup).await? {
        return Err(invalid());
    }
    Ok(json!({"name":name,"status":row["status"],"source":vm,"pinned":true,"backup":true}))
}

pub(crate) async fn retained<H: Host>(
    host: &H,
    cfg: &Connection,
    row: &Value,
) -> Result<Option<Backup>, HostError> {
    let name = row["name"]
        .as_str()
        .filter(|v| valid_id(v))
        .ok_or_else(invalid)?;
    let storage_key = key(cfg, name);
    let Some(mut backup) = store::read::<_, Backup>(host, &storage_key).await? else {
        return Ok(None);
    };
    if backup.name != name
        || row["createdAt"] != backup.created_at
        || row["sourceSandboxId"] != backup.source
        || !valid_id(&backup.source)
        || backup.labels["nacho_source_vm"] != backup.source
    {
        return Ok(None);
    }
    let Some(generation) = backup.labels["nacho_generation"]
        .as_str()
        .and_then(|s| s.parse().ok())
    else {
        return Ok(None);
    };
    let mut original = cfg.clone();
    original.generation = generation;
    let scope = Scope::new(host, &original, None).await?;
    if !crate::ownership::matches_scope(&json!({"labels":backup.labels}), cfg, scope.labels())
        || backup.labels["nacho_backup"] != "true"
        || backup.labels["nacho_pinned"] != "true"
    {
        return Ok(None);
    }
    if row["status"] == "ready" {
        let id = row["snapshotId"]
            .as_str()
            .filter(|s| valid_id(s))
            .ok_or_else(invalid)?;
        if let Some(previous) = &backup.snapshot_id {
            if previous != id {
                return Ok(None);
            }
        } else {
            let old = backup.clone();
            backup.snapshot_id = Some(id.into());
            if !store::swap(host, &storage_key, Some(&old), &backup).await? {
                return Err(invalid());
            }
        }
    }
    Ok(Some(backup))
}

pub fn restore_generation(name: &str) -> Result<u64, HostError> {
    u64::from_str_radix(&digest(name)[..12], 16).map_err(|_| invalid())
}

pub async fn restore_scope<H: Host>(
    host: &H,
    cfg: &Connection,
    name: &str,
) -> Result<Scope, HostError> {
    if !valid_id(name) {
        return Err(invalid());
    }
    let response = boat_json(host, cfg, "GET", &format!("/saved-snapshots/{name}"), None).await?;
    let row = &response["snapshot"];
    if response["ok"] != true || row["name"] != name || row["status"] != "ready" {
        return Err(invalid());
    }
    let backup = retained(host, cfg, row).await?.ok_or_else(invalid)?;
    let mut scope = Scope::new(host, cfg, None).await?;
    scope.tag_restore(&backup.name);
    Ok(scope)
}

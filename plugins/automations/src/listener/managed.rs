use nacho_contracts::storage::KvDeleteReq;
use nacho_contracts::tools::{InvokeToolReq, InvokeToolRes};

use super::*;
use crate::host::call_void;
use filter::invalid;

#[derive(Serialize, Deserialize)]
struct Plan {
    session: String,
    action: String,
    config: filter::Config,
    id: Option<String>,
    revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved_zone: Option<nacho_contracts::permissions::ZoneGrants>,
    #[serde(default)]
    permission_mode: Option<PermissionMode>,
    #[serde(default)]
    enabled: Option<bool>,
}

pub(super) async fn submit(
    host: &impl Host,
    mut request: InvokeToolReq,
    config: filter::Config,
    item: Option<Listener>,
) -> Result<InvokeToolRes, HostError> {
    let change = matches!(
        request.tool_name.as_str(),
        "listener_create" | "listener_update"
    );
    if change || request.tool_name == "listener_resume" {
        check_hook(host, &request.session_id, &config.repository, true).await?
    }
    let permission_mode = if change {
        Some(program::mode(host, &request.session_id).await?)
    } else {
        item.as_ref().and_then(|i| i.permission_mode)
    };
    let mut plan = Plan {
        approved_zone: if change {
            crate::program::snapshot_zone(host, &request.session_id).await?
        } else {
            item.as_ref().and_then(|i| i.approved_zone.clone())
        },
        permission_mode,
        enabled: request.arguments["enabled"].as_bool(),
        session: request.session_id.clone(),
        action: request.tool_name.clone(),
        config,
        revision: item.as_ref().map_or(0, |i| i.revision),
        id: item.map(|i| i.id),
    };
    if matches!(plan.action.as_str(), "listener_pause" | "listener_delete")
        && let Some(id) = &plan.id
    {
        suspend(host, id, plan.revision).await?;
        plan.revision += 1;
    }
    request.arguments = encode(&plan)?;
    call_json(host, services::GITHUB, "submit_listener", &request).await
}

async fn suspend(host: &impl Host, id: &str, revision: u64) -> Result<(), HostError> {
    for _ in 0..RETRIES {
        let item = load(host, id).await?.ok_or_else(conflict)?;
        if item.revision != revision || item.changing_until > host.now_ms() {
            return Err(conflict());
        }
        let mut next = item.clone();
        next.enabled = false;
        next.revision += 1;
        if save(host, Some(&item), &next).await? {
            changed(host, &next).await;
            return Ok(());
        }
    }
    Err(conflict())
}

async fn claim(host: &impl Host, plan: &Plan) -> Result<Listener, HostError> {
    let existing = match plan.id.as_deref() {
        Some(id) => Some(load(host, id).await?.ok_or_else(conflict)?),
        None => None,
    };
    let mut item = match &existing {
        Some(item) => item.clone(),
        None => tools::create(host, &plan.session, plan.config.clone())?,
    };
    if item.target_session_id != plan.session
        || item.config.repository != plan.config.repository
        || item.revision != plan.revision
        || item.changing_until > host.now_ms()
    {
        return Err(conflict());
    }
    if existing.is_none() {
        item.permission_mode = plan.permission_mode;
        item.approved_zone = plan.approved_zone.clone();
    }
    item.changing_until = host.now_ms().saturating_add(60_000);
    item.revision += 1;
    if !save(host, existing.as_ref(), &item).await? {
        return Err(conflict());
    }
    Ok(item)
}

pub(crate) async fn apply(host: &impl Host, input: Value) -> Result<Value, HostError> {
    let mut plan: Plan = decode(input["plan"].clone())?;
    plan.config.validate(plan.permission_mode.is_some())?;
    if matches!(plan.action.as_str(), "listener_create" | "listener_update")
        && let Some(approved) = plan.permission_mode
        && program::mode(host, &plan.session).await? != approved
    {
        return Err(conflict());
    }
    if matches!(plan.action.as_str(), "listener_create" | "listener_update") {
        plan.approved_zone =
            crate::program::verify_zone_at_most(host, &plan.session, plan.approved_zone.as_ref())
                .await?;
    }
    let item = claim(host, &plan).await?;
    let active = match plan.action.as_str() {
        "listener_create" => plan.enabled.unwrap_or(true),
        "listener_resume" => true,
        "listener_update" => item.enabled,
        _ => false,
    };
    let events: std::collections::BTreeSet<_> = plan
        .config
        .events
        .iter()
        .filter_map(|s| s.split('.').next())
        .collect();
    let sync = json!({
        "session": item.target_session_id, "id": item.id, "repository": plan.config.repository,
        "action":plan.action, "events":events, "active":active, "delete":plan.action == "listener_delete",
        "expected_generation": input["expected_generation"],
        "expected_policy_revision": input["expected_policy_revision"],
        "origin":host.public_origin(),
    });
    let outcome = host
        .call(services::GITHUB, "sync_hook", sync)
        .await
        .and_then(|result| {
            if plan.action == "listener_delete" {
                return (result["deleted"] == true)
                    .then_some(None)
                    .ok_or_else(|| invalid("GitHub webhook removal was not confirmed"));
            }
            if plan.action == "listener_pause" && result["deleted"] == true {
                return Ok(None);
            }
            let hook_id = result["hook_id"]
                .as_u64()
                .filter(|id| *id != 0)
                .ok_or_else(|| {
                    invalid("Update the connected Nacho Worker to manage GitHub listeners")
                })?;
            Ok(Some((hook_id, result["local"] == true)))
        });
    finish(host, &item, plan, active, outcome).await
}

async fn finish(
    host: &impl Host,
    claim: &Listener,
    plan: Plan,
    active: bool,
    outcome: Result<Option<(u64, bool)>, HostError>,
) -> Result<Value, HostError> {
    for _ in 0..RETRIES {
        let item = load(host, &claim.id).await?.ok_or_else(conflict)?;
        if item.revision != claim.revision {
            return Err(conflict());
        }
        let mut next = item.clone();
        next.changing_until = 0;
        match &outcome {
            Ok(None) if plan.action == "listener_delete" => return remove(host, &item.id).await,
            Ok(None) => {
                next.hook_id = None;
                next.enabled = false;
                next.last_error = None;
                next.last_status = Some("synced".into());
            }
            Ok(Some((id, local))) => {
                next.hook_id = Some(*id);
                next.local = *local;
                next.enabled = active;
                if plan.action == "listener_update" {
                    next.pending.clear();
                }
                next.config = plan.config.clone();
                next.permission_mode = plan.permission_mode;
                next.approved_zone = plan.approved_zone.clone();
                next.last_error = None;
                next.last_status = Some("synced".into());
            }
            Err(error) => {
                next.last_error = Some(crate::model::bounded_output(&error.message));
                next.last_status = Some("sync_failed".into());
            }
        }
        if !save(host, Some(&item), &next).await? {
            continue;
        }
        changed(host, &next).await;
        if let Err(error) = outcome {
            let retry = if next.hook_id.is_some() {
                "Retry the same change."
            } else {
                "Retry with listener_resume or remove with listener_delete."
            };
            return Err(invalid(format!("{}: {} {retry}", next.id, error.message)));
        }
        relay::schedule(host, &next, 100).await?;
        if next.enabled && !next.pending.is_empty() {
            delivery::arm(host, &next.id, 100).await?;
        }
        return Ok(next.view(host));
    }
    Err(conflict())
}

async fn remove(host: &impl Host, id: &str) -> Result<Value, HostError> {
    let req = KvDeleteReq {
        namespace: NS.into(),
        key: id.into(),
    };
    call_void(host, services::STORAGE, "kv_delete", &req).await?;
    let result = json!({"deleted":true, "id":id});
    let _ = host.emit(crate::manifest::UI_TOPIC, result.clone()).await;
    Ok(result)
}

pub(super) async fn check_hook(
    host: &impl Host,
    id: &str,
    repo: &str,
    write: bool,
) -> Result<(), HostError> {
    use nacho_contracts::permissions::{PermissionValue as V, allowlist_contains_ci};
    let zone = crate::program::snapshot_zone(host, id)
        .await?
        .ok_or_else(|| invalid("Missing permissions"))?;
    if !matches!(zone.grants.get("github.access"),Some(V::Enum(v)) if matches!(v.as_str(),"ask"|"full_access") || (!write && v == "read_only"))
        || zone.grants.get("github.webhooks") != Some(&V::Bool(true))
        || !matches!(zone.grants.get("github.repos"),Some(V::Allowlist(list)) if allowlist_contains_ci(list,repo))
    {
        return Err(invalid("Repository webhooks denied"));
    }
    Ok(())
}

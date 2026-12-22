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
}

pub(super) async fn submit(
    host: &impl Host,
    mut request: InvokeToolReq,
    config: filter::Config,
    item: Option<Listener>,
) -> Result<InvokeToolRes, HostError> {
    let plan = Plan {
        session: request.session_id.clone(),
        action: request.tool_name.clone(),
        config,
        revision: item.as_ref().map_or(0, |i| i.revision),
        id: item.map(|i| i.id),
    };
    request.arguments = encode(&plan)?;
    call_json(host, services::GITHUB, "submit_listener", &request).await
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
    item.changing_until = host.now_ms().saturating_add(60_000);
    item.revision += 1;
    if !save(host, existing.as_ref(), &item).await? {
        return Err(conflict());
    }
    Ok(item)
}

pub(crate) async fn apply(host: &impl Host, input: Value) -> Result<Value, HostError> {
    let plan: Plan = decode(input["plan"].clone())?;
    plan.config.validate()?;
    let item = claim(host, &plan).await?;
    let active = match plan.action.as_str() {
        "listener_create" | "listener_resume" => true,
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
        "events":events, "active":active, "delete":plan.action == "listener_delete",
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
            let hook_id = result["hook_id"]
                .as_u64()
                .filter(|id| *id != 0)
                .ok_or_else(|| {
                    invalid("Update the connected Nacho Worker to manage GitHub listeners")
                })?;
            Ok(Some((hook_id, result["local"] == true)))
        });
    finish(host, &item, plan.config, active, outcome).await
}

async fn finish(
    host: &impl Host,
    claim: &Listener,
    config: filter::Config,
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
            Ok(None) => return remove(host, &item.id).await,
            Ok(Some((id, local))) => {
                next.hook_id = Some(*id);
                next.local = *local;
                next.enabled = active;
                next.config = config.clone();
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

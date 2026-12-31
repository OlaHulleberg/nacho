use crate::{
    host::{Host, HostError, decode, encode},
    store,
};
use nacho_contracts::{permissions::*, services, topics};
use serde_json::{Value, json};
use std::collections::BTreeSet;

fn invalid(message: impl Into<String>) -> HostError {
    HostError::new("invalid_permission", message)
}

pub async fn dispatch(
    host: &impl Host,
    service: &str,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    if service != services::PERMISSIONS {
        return Err(invalid(service));
    }
    inbound::prepare(host,method).await?;
    let result = match method {
        "accessible_zones" => return encode(&inbound::accessible(host, decode(input)?).await?),
        "add_inbound_zone" => inbound::add(host, decode(input)?).await?,
        "remove_inbound_zone" => inbound::remove(host, decode(input)?).await?,
        "register" => register(host, decode(input)?).await?,
        "unregister_plugin" => unregister(host, decode(input)?).await?,
        "list_specs" => {
            return encode(&ListPermissionSpecsRes {
                specs: active(host).await?,
            });
        }
        "list_zones" => {
            return encode(&ListZonesRes {
                zones: zones::list(host).await?,
            });
        }
        "create_zone" => zones::create(host, decode(input)?).await?,
        "update_zone" => zones::update(host, decode(input)?).await?,
        "delete_zone" => zones::delete(host, decode(input)?).await?,
        "effective_grants" => return encode(&zones::effective(host, decode(input)?).await?),
        "get_zone" => return zones::get(host, input).await,
        "set_zone_grant" => {
            let revision = input["expected_revision"].as_u64();
            set(host, decode(input)?, revision).await?
        }
        "evaluate" => {
            let mode = decode(input["permission_mode"].clone())?;
            return encode(&evaluate(host, decode(input)?, mode).await?);
        }
        "narrow" => narrow(host, input).await?,
        "reset_zone" => zones::reset(host, decode(input)?).await?,
        "clear_remembered" => Value::Null,
        _ => return Err(HostError::new("unknown_method", method)),
    };
    let _ = host
        .emit(topics::PERMISSIONS_UPDATED, json!({"action":method}))
        .await;
    Ok(result)
}

pub async fn on_event(host: &impl Host, topic: &str, data: Value) {
    if topic == topics::PLUGIN_DEACTIVATED {
        let _ = dispatch(host, services::PERMISSIONS, "unregister_plugin", data).await;
    }
}

fn key(s: &PermissionSpec) -> String {
    format!("{}::{}", s.plugin_id, s.id)
}

async fn register(host: &impl Host, r: RegisterPermissionReq) -> Result<Value, HostError> {
    let s = r.spec;
    if [&s.id, &s.plugin_id]
        .iter()
        .any(|v| v.trim().is_empty() || v.contains("::"))
        || s.plugin_id != r.plugin_id
        || s.isolated_default
            .as_ref()
            .is_some_and(|v| !is_at_most(&s, v, v))
        || !value_matches_kind(s.kind, &s.default_value)
        || !is_at_most(&s, &s.default_value, &s.default_value)
    {
        return Err(invalid("invalid spec or default"));
    }
    if zones::builtins().iter().any(|v| v.id == s.id)
        || store::specs(host)
            .await?
            .iter()
            .any(|other| other.id == s.id && other.plugin_id != s.plugin_id)
    {
        return Err(invalid("permission already owned"));
    }
    store::put(host, SPECS_NAMESPACE, &key(&s), encode(&s)?).await?;
    Ok(Value::Null)
}

async fn unregister(
    host: &impl Host,
    r: UnregisterPermissionPluginReq,
) -> Result<Value, HostError> {
    for s in store::specs(host)
        .await?
        .iter()
        .filter(|s| s.plugin_id == r.plugin_id)
    {
        store::delete(host, SPECS_NAMESPACE, &key(s)).await?
    }
    Ok(Value::Null)
}

async fn active(host: &impl Host) -> Result<Vec<PermissionSpec>, HostError> {
    let mut specs = store::specs(host).await?;
    specs.retain(|s| s.id != "orchestration.threads");
    match host
        .call(services::KERNEL_CONTROL, "status", Value::Null)
        .await
    {
        Ok(data) => {
            let plugins = data["plugins"]
                .as_array()
                .ok_or_else(|| invalid("invalid kernel status"))?;
            specs.retain(|s| {
                plugins
                    .iter()
                    .any(|p| p["state"] == "Active" && p["id"] == s.plugin_id)
            });
        }
        Err(e)
            if matches!(e.code.as_str(), "unknown_service" | "service_not_found")
                || e.message
                    .contains(&format!("service '{}' not found", services::KERNEL_CONTROL)) => {}
        Err(e) => return Err(e),
    }
    specs.extend(zones::builtins());
    specs.sort_by(|a, b| (&a.group, a.order, &a.id).cmp(&(&b.group, b.order, &b.id)));
    Ok(specs)
}

fn normalize(id: &str) -> &str {
    if id.trim().is_empty() {
        ROOT_ZONE_ID
    } else {
        id
    }
}

fn root() -> ZoneGrants {
    ZoneGrants {
        named: true,
        inbound_grants: Default::default(),
        label: "Root".into(),
        zone_id: ROOT_ZONE_ID.into(),
        parent_zone_id: None,
        grants: Grants::new(),
        revision: 0,
    }
}

async fn raw(host: &impl Host, id: &str) -> Result<ZoneGrants, HostError> {
    match store::read(host, id).await? {
        Some(z) if z.zone_id == id && (id == ROOT_ZONE_ID || z.parent_zone_id.is_some()) => Ok(z),
        None if id == ROOT_ZONE_ID => Ok(root()),
        _ => Err(invalid("missing or invalid zone")),
    }
}

async fn resolve(
    host: &impl Host,
    specs: &[PermissionSpec],
    id: &str,
) -> Result<GetZoneGrantsRes, HostError> {
    let mut seen = BTreeSet::new();
    let mut chain = vec![];
    let mut zone = raw(host, normalize(id)).await?;
    while zone.zone_id != ROOT_ZONE_ID {
        if !seen.insert(zone.zone_id.clone()) {
            return Err(invalid("cycle in zone ancestry"));
        }
        let parent = raw(host, zone.parent_zone_id.as_deref().unwrap_or(ROOT_ZONE_ID)).await?;
        chain.push(zone);
        zone = parent;
    }
    inbound::split_threads(&mut zone.grants);
    zone.grants = specs
        .iter()
        .map(|s| {
            (
                s.id.clone(),
                zone.grants.get(&s.id).unwrap_or(&s.default_value).clone(),
            )
        })
        .collect();
    let mut parent_effective = None;
    for mut child in chain.into_iter().rev() {
        inbound::split_threads(&mut child.grants);
        if child.named {
            for s in specs {
                child.grants.entry(s.id.clone()).or_insert_with(|| {
                    s.isolated_default
                        .as_ref()
                        .unwrap_or(&s.default_value)
                        .clone()
                });
            }
        }
        child.grants.retain(|id, _| zone.grants.contains_key(id));
        child.grants = meet_grants(specs, &zone.grants, &child.grants).map_err(invalid)?;
        parent_effective = Some(zone.grants);
        zone = child;
    }
    Ok(GetZoneGrantsRes {
        zone,
        parent_effective,
    })
}

async fn save(
    host: &impl Host,
    zone: &mut ZoneGrants,
    previous: Option<&ZoneGrants>,
) -> Result<(), HostError> {
    zone.revision = zone
        .revision
        .checked_add(1)
        .ok_or_else(|| invalid("revision overflow"))?;
    let write =
        json!({"namespace":ZONES_NAMESPACE,"key":zone.zone_id,"value":zone,"expected":previous});
    if host
        .call(services::STORAGE, "kv_compare_put", write)
        .await?
        != true
    {
        return Err(HostError::new(
            "conflict",
            "Zone changed; retry the operation",
        ));
    }
    Ok(())
}

async fn set(
    host: &impl Host,
    r: SetZoneGrantReq,
    revision: Option<u64>,
) -> Result<Value, HostError> {
    let specs = active(host).await?;
    let s = specs
        .iter()
        .find(|s| s.id == r.spec_id)
        .ok_or_else(|| invalid("unknown_permission_spec"))?;
    let id = normalize(&r.zone_id);
    if r.source_zone_id.is_some() {
        return inbound::set(host, s, r, revision).await;
    }
    let parent = resolve(host, &specs, id).await?.parent_effective;
    let limit = parent
        .as_ref()
        .and_then(|p| p.get(&s.id))
        .unwrap_or(&r.value);
    if !is_at_most(s, &r.value, limit) {
        return Err(invalid("invalid grant or exceeds parent"));
    }
    let previous = store::read(host, id).await?;
    let mut zone = match &previous {
        Some(zone) if zone.zone_id == id => zone.clone(),
        None if id == ROOT_ZONE_ID => root(),
        _ => return Err(invalid("missing or invalid zone")),
    };
    if revision.is_some_and(|rev| rev != zone.revision) {
        return Err(HostError::new("conflict", "Zone changed"));
    }
    zone.grants.insert(r.spec_id, r.value);
    save(host, &mut zone, previous.as_ref()).await?;
    encode(&zone)
}

async fn narrow(host: &impl Host, input: Value) -> Result<Value, HostError> {
    let mut r: NarrowGrantsReq = decode(input.clone())?;
    if let Some(parent) = input["parent_session_id"].as_str() {
        r.parent_zone_id = zones::parent(host, parent, &r.zone_id).await?;
    }
    let parent = normalize(&r.parent_zone_id);
    if normalize(&r.zone_id) == ROOT_ZONE_ID || parent == r.zone_id {
        return Err(invalid("invalid child zone"));
    }
    let specs = active(host).await?;
    let ceiling = resolve(host, &specs, parent).await?.zone;
    let previous = store::read(host, &r.zone_id).await?;
    if previous
        .as_ref()
        .is_some_and(|z| z.named || z.parent_zone_id.as_deref() != Some(parent))
    {
        return Err(invalid("cannot reparent zone"));
    }
    let mut grants = meet_grants(&specs, &ceiling.grants, &r.requested).map_err(invalid)?;
    if let Some(old) = &previous {
        grants = meet_grants(&specs, &old.grants, &grants).map_err(invalid)?;
    }
    let mut zone = ZoneGrants {
        named: false,
        inbound_grants: Default::default(),
        label: String::new(),
        zone_id: r.zone_id,
        parent_zone_id: Some(parent.into()),
        grants,
        revision: previous.as_ref().map_or(0, |z| z.revision),
    };
    save(host, &mut zone, previous.as_ref()).await?;
    encode(&NarrowGrantsRes { zone })
}

async fn evaluate(
    host: &impl Host,
    r: EvaluatePermissionReq,
    mode: Option<nacho_contracts::llm::PermissionMode>,
) -> Result<EvaluatePermissionRes, HostError> {
    let specs = active(host).await?;
    let Some(spec) = specs.iter().find(|s| s.id == r.spec_id) else {
        return Ok(EvaluatePermissionRes {
            allowed: false,
            requires_approval: false,
            effective: None,
            enforcement: None,
            revision: 0,
            reason: Some("unknown_permission_spec".into()),
        });
    };
    let (named, id) = zones::caller_zones(host, &r).await?;
    let zone = match resolve(host, &specs, &id).await {
        Ok(result) => result.zone,
        Err(_) if id != ROOT_ZONE_ID => return Ok(zones::denied(spec)),
        Err(e) => return Err(e),
    };
    let effective = zone
        .grants
        .get(&spec.id)
        .ok_or_else(|| invalid("missing grant"))?;
    let req = PermissionReq {
        spec_id: r.spec_id,
        item: r.item,
        value: r.min_value,
    };
    if let Some(target) = r
        .target_zone_id
        .as_deref()
        .map(normalize)
        .filter(|z| *z != named)
    {
        let Ok(target) = raw(host, target).await else {
            return Ok(zones::denied(spec));
        };
        if !inbound::named(&target) {
            return Ok(zones::denied(spec));
        }
        let mut res = evaluate_inbound(spec, effective, &target, &named, &req);
        res.requires_approval = res.allowed && review(&spec.id, mode);
        return Ok(res);
    }
    let allowed = evaluate_value(spec, effective, &req);
    Ok(EvaluatePermissionRes {
        allowed,
        requires_approval: allowed && review(&spec.id, mode),
        effective: Some(effective.clone()),
        enforcement: Some(spec.enforcement),
        revision: zone.revision,
        reason: (!allowed).then(|| "permission_denied".into()),
    })
}

fn review(id: &str, mode: Option<nacho_contracts::llm::PermissionMode>) -> bool {
    use nacho_contracts::llm::PermissionMode;
    match mode {
        None | Some(PermissionMode::FullAccess) => false,
        Some(m) => {
            matches!(
                id,
                "tools.shell" | "tools.code_exec" | "orchestration.transfer_file"
            ) || (id == "tools.fs_write" && m == PermissionMode::Supervised)
        }
    }
}

mod inbound;
mod zones;

use super::*;
pub(super) fn named(z: &ZoneGrants) -> bool {
    z.named || z.zone_id == ROOT_ZONE_ID
}

pub(super) fn seed(zone: &mut ZoneGrants, specs: &[PermissionSpec]) {
    let grants = specs
        .iter()
        .filter(|s| s.scope == PermissionScope::CrossZone)
        .map(|s| (s.id.clone(), s.default_value.clone()))
        .collect();
    if let Some(parent) = &zone.parent_zone_id {
        zone.inbound_grants.insert(parent.clone(), grants);
    }
}

async fn pending(host: &impl Host, key: &str) -> Result<bool, HostError> {
    let result = host
        .call(
            services::STORAGE,
            "kv_get",
            json!({"namespace":"permissions_meta","key":key}),
        )
        .await?;
    Ok(result["value"] != true)
}

pub(super) fn split_threads(grants: &mut Grants) {
    if let Some(value) = grants.remove("orchestration.threads") {
        for key in ["read", "launch", "send", "archive"] {
            grants
                .entry(format!("orchestration.{key}"))
                .or_insert_with(|| value.clone());
        }
    }
}

pub(super) async fn prepare(host: &impl Host, method: &str) -> Result<(), HostError> {
    if !host.authority() || matches!(method, "register" | "unregister_plugin" | "list_specs") {
        return Ok(());
    }
    migrate(host).await
}

async fn migrate(host: &impl Host) -> Result<(), HostError> {
    let split = "split_orchestration_v1";
    let inbound = "inbound_grants_v1";
    let do_split = pending(host, split).await?;
    let do_seed = pending(host, inbound).await?;
    if !do_split && !do_seed {
        return Ok(());
    }
    let specs = active(host).await?;
    for old in zones::all(host).await? {
        let mut next = old.clone();
        if do_split {
            split_threads(&mut next.grants);
        }
        if do_seed && old.named && old.zone_id != ROOT_ZONE_ID && old.inbound_grants.is_empty() {
            seed(&mut next, &specs);
        }
        if next != old {
            save(host, &mut next, Some(&old)).await?;
        }
    }
    for key in [split, inbound] {
        store::put(host, "permissions_meta", key, json!(true)).await?;
    }
    Ok(())
}

pub(super) async fn scrub(host: &impl Host, id: &str) -> Result<(), HostError> {
    for old in zones::all(host).await? {
        let mut next = old.clone();
        if named(&old) && next.inbound_grants.remove(id).is_some() {
            save(host, &mut next, Some(&old)).await?;
        }
    }
    Ok(())
}

async fn change(
    host: &impl Host,
    id: &str,
    revision: Option<u64>,
    update: impl FnOnce(&mut ZoneGrants),
) -> Result<Value, HostError> {
    let old = store::read(host, id).await?;
    let mut zone = match &old {
        Some(z) if z.zone_id == id && named(z) => z.clone(),
        None if id == ROOT_ZONE_ID => root(),
        _ => return Err(invalid("Unknown target")),
    };
    if revision.is_some_and(|rev| rev != zone.revision) {
        return Err(HostError::new("conflict", "Zone changed"));
    }
    update(&mut zone);
    save(host, &mut zone, old.as_ref()).await?;
    encode(&zone)
}

async fn validate_source(host: &impl Host, id: &str, src: &str) -> Result<(), HostError> {
    if !valid_source_zone_id(src)
        || src == id
        || src != ANY_SOURCE_ZONE && !named(&raw(host, src).await?)
    {
        return Err(invalid("Invalid inbound source"));
    }
    Ok(())
}

pub(super) async fn add(host: &impl Host, r: RemoveInboundZoneReq) -> Result<Value, HostError> {
    validate_source(host, &r.zone_id, &r.source_zone_id).await?;
    change(host, &r.zone_id, r.expected_revision, |zone| {
        zone.inbound_grants.entry(r.source_zone_id).or_default();
    })
    .await
}

pub(super) async fn set(
    host: &impl Host,
    s: &PermissionSpec,
    r: SetZoneGrantReq,
    revision: Option<u64>,
) -> Result<Value, HostError> {
    let src = r.source_zone_id.ok_or_else(|| invalid("Missing source"))?;
    let id = normalize(&r.zone_id);
    validate_source(host, id, &src).await?;
    if s.scope != PermissionScope::CrossZone || !is_at_most(s, &r.value, &r.value) {
        return Err(invalid("Invalid inbound grant"));
    }
    change(host, id, revision, |zone| {
        zone.inbound_grants
            .entry(src)
            .or_default()
            .insert(r.spec_id, r.value);
    })
    .await
}

pub(super) async fn remove(host: &impl Host, r: RemoveInboundZoneReq) -> Result<Value, HostError> {
    change(host, &r.zone_id, r.expected_revision, |zone| {
        zone.inbound_grants.remove(&r.source_zone_id);
    })
    .await
}

pub(super) async fn accessible(
    host: &impl Host,
    r: AccessibleZonesReq,
) -> Result<AccessibleZonesRes, HostError> {
    let specs = active(host).await?;
    let mut zones = Vec::new();
    let Some(spec) = specs.iter().find(|s| s.id == r.spec_id) else {
        return Ok(AccessibleZonesRes { zones });
    };
    let req = PermissionReq::enabled(&r.spec_id);
    let query = EvaluatePermissionReq {
        zone_id: r.zone_id,
        session_id: r.session_id,
        spec_id: r.spec_id,
        item: None,
        min_value: None,
        target_zone_id: None,
    };
    let (caller, id) = zones::caller_zones(host, &query).await?;
    let zone = resolve(host, &specs, &id).await?.zone;
    let value = zone
        .grants
        .get(&spec.id)
        .ok_or_else(|| invalid("missing grant"))?;
    for target in zones::list(host).await? {
        let allowed = if target.zone_id == caller {
            evaluate_value(spec, value, &req)
        } else {
            evaluate_inbound(spec, value, &target, &caller, &req).allowed
        };
        if allowed {
            zones.push(target.zone_id)
        }
    }
    Ok(AccessibleZonesRes { zones })
}

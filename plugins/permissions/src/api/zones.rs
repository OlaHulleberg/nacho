use super::*;
use nacho_contracts::{
    session::{GetSessionRes, ListSessionsRes},
    storage::KvListRes,
};

pub(super) fn builtins() -> Vec<PermissionSpec> {
    let mut local = RegisterPermissionReq::tool_gate(
        crate::manifest::ID,
        "Runtime",
        "runtime.allow_local",
        "Allow local runtime",
        0,
    )
    .spec;
    local.enforcement = PermissionEnforcement::Authority;
    local.isolated_default = Some(PermissionValue::Bool(false));
    let projects = PermissionSpec {
        id: "workspaces.allowed_projects".into(),
        group: "Workspaces".into(),
        label: "Allowed projects".into(),
        kind: PermissionKind::Allowlist,
        default_value: PermissionValue::Allowlist(AllowlistValue::Unrestricted),
        isolated_default: Some(PermissionValue::Allowlist(AllowlistValue::List(
            Default::default(),
        ))),
        ..local.clone()
    };
    vec![local, projects]
}

pub(super) async fn caller_zones(
    host: &impl Host,
    r: &EvaluatePermissionReq,
) -> Result<(String, String), HostError> {
    let Some(id) = r.session_id.as_deref().filter(|id| !id.is_empty()) else {
        let named = normalize(&r.zone_id).to_owned();
        return Ok((named.clone(), named));
    };
    session_zones(host, id).await
}
async fn session_zones(host: &impl Host, id: &str) -> Result<(String, String), HostError> {
    let named = session_zone(host, id).await?;
    let effective = if id != ROOT_ZONE_ID && store::read(host, id).await?.is_some_and(|z| !z.named)
    {
        id.into()
    } else {
        named.clone()
    };
    Ok((named, effective))
}

pub(super) async fn all(host: &impl Host) -> Result<Vec<ZoneGrants>, HostError> {
    let data: KvListRes = decode(
        host.call(
            services::STORAGE,
            "kv_list",
            json!({"namespace":ZONES_NAMESPACE,"prefix":""}),
        )
        .await?,
    )?;
    data.entries.into_iter().map(|e| decode(e.value)).collect()
}

pub(super) async fn list(host: &impl Host) -> Result<Vec<ZoneGrants>, HostError> {
    let mut root = raw(host, ROOT_ZONE_ID).await?;
    root.named = true;
    root.label = "Root".into();
    let mut list = vec![root];
    list.extend(
        all(host)
            .await?
            .into_iter()
            .filter(|z| z.named && z.zone_id != ROOT_ZONE_ID),
    );
    Ok(list)
}

async fn validate(host: &impl Host, z: &ZoneGrants) -> Result<(), HostError> {
    if !valid_zone_id(&z.zone_id)
        || z.label.trim().is_empty()
        || z.label.chars().count() > 64
        || z.label.chars().any(char::is_control)
    {
        return Err(invalid("Invalid zone id or label"));
    }
    let specs = active(host).await?;
    let parent = resolve(
        host,
        &specs,
        z.parent_zone_id.as_deref().unwrap_or(ROOT_ZONE_ID),
    )
    .await?
    .zone;
    if !parent.named && parent.zone_id != ROOT_ZONE_ID {
        return Err(invalid("Invalid parent"));
    }
    for (id, v) in &z.grants {
        let s = specs
            .iter()
            .find(|s| &s.id == id)
            .ok_or_else(|| invalid("unknown spec"))?;
        if !is_at_most(
            s,
            v,
            parent
                .grants
                .get(id)
                .ok_or_else(|| invalid("missing ceiling"))?,
        ) {
            return Err(invalid("Invalid grant or exceeds parent"));
        }
    }
    Ok(())
}

pub(super) async fn create(host: &impl Host, r: CreateZoneReq) -> Result<Value, HostError> {
    if r.zone_id == ROOT_ZONE_ID {
        return Err(invalid("reserved zone"));
    }
    let mut zone = ZoneGrants {
        named: true,
        inbound_grants: Default::default(),
        label: r.label,
        zone_id: r.zone_id,
        parent_zone_id: Some(normalize(&r.parent_zone_id).into()),
        grants: r.grants,
        revision: 0,
    };
    validate(host, &zone).await?;
    if r.grant_parent_inbound {
        inbound::seed(&mut zone, &active(host).await?);
    }
    save(host, &mut zone, None).await?;
    encode(&zone)
}

async fn existing(host: &impl Host, id: &str, revision: u64) -> Result<ZoneGrants, HostError> {
    let zone = raw(host, id).await?;
    if id == ROOT_ZONE_ID || !zone.named {
        return Err(invalid("Not an editable zone"));
    }
    if zone.revision != revision {
        return Err(HostError::new("conflict", "Zone changed"));
    }
    Ok(zone)
}

pub(super) async fn update(host: &impl Host, r: UpdateZoneReq) -> Result<Value, HostError> {
    let old = existing(host, &r.zone_id, r.expected_revision).await?;
    let mut zone = ZoneGrants {
        label: r.label,
        grants: r.grants,
        ..old.clone()
    };
    validate(host, &zone).await?;
    save(host, &mut zone, Some(&old)).await?;
    encode(&zone)
}

pub(super) async fn delete(host: &impl Host, r: DeleteZoneReq) -> Result<Value, HostError> {
    let id = r.zone_id;
    let sessions: ListSessionsRes = decode(
        host.call(services::SESSION, "list_sessions", json!({}))
            .await?,
    )?;
    if sessions
        .sessions
        .iter()
        .any(|s| !s.archived && s.zone_id == id)
        || all(host)
            .await?
            .iter()
            .any(|z| z.parent_zone_id.as_ref() == Some(&id))
    {
        return Err(HostError::new(
            "zone_in_use",
            "Zone has threads or children",
        ));
    }
    let previous = existing(host, &id, r.expected_revision).await?;
    inbound::scrub(host, &id).await?;
    let mut tombstone = ZoneGrants {
        named: false,
        parent_zone_id: None,
        grants: Grants::new(),
        ..previous.clone()
    };
    save(host, &mut tombstone, Some(&previous)).await?;
    store::delete(host, ZONES_NAMESPACE, &id).await?;
    Ok(Value::Null)
}

async fn session_zone(host: &impl Host, id: &str) -> Result<String, HostError> {
    let res: GetSessionRes = decode(
        host.call(services::SESSION, "get_session", json!({"id":id}))
            .await?,
    )?;
    res.session
        .map(|s| s.zone_id)
        .ok_or_else(|| invalid("Unknown session"))
}

pub(super) async fn parent(
    host: &impl Host,
    parent: &str,
    child: &str,
) -> Result<String, HostError> {
    let from = session_zone(host, parent).await?;
    let res: GetSessionRes = decode(
        host.call(services::SESSION, "get_session", json!({"id":child}))
            .await?,
    )?;
    let child = res.session.ok_or_else(|| invalid("Unknown session"))?;
    let spec = if child.is_subagent() {
        "orchestration.delegate"
    } else {
        "orchestration.launch"
    };
    let to = child.zone_id;
    if from != to {
        if !evaluate(
            host,
            decode(json!({"session_id":parent,"target_zone_id":to,"spec_id":spec}))?,
            None,
        )
        .await?
        .allowed
        {
            return Err(invalid("zone_forbidden"));
        }
        return Ok(to);
    }
    if store::read(host, parent).await?.is_some_and(|z| !z.named) {
        return Ok(parent.into());
    }
    Ok(from)
}

pub(super) fn denied(s: &PermissionSpec) -> EvaluatePermissionRes {
    EvaluatePermissionRes {
        allowed: false,
        requires_approval: false,
        effective: Some(minimum_value(s)),
        enforcement: Some(s.enforcement),
        revision: 0,
        reason: Some("unknown_zone".into()),
    }
}

pub(super) async fn effective(
    host: &impl Host,
    req: EffectiveGrantsReq,
) -> Result<EffectiveGrantsRes, HostError> {
    let specs = active(host).await?;
    match resolve(host, &specs, &req.zone_id).await {
        Ok(data) => Ok(EffectiveGrantsRes {
            grants: data.zone.grants,
            revision: data.zone.revision,
        }),
        Err(_) if normalize(&req.zone_id) != ROOT_ZONE_ID => Ok(EffectiveGrantsRes {
            grants: specs
                .iter()
                .map(|s| (s.id.clone(), minimum_value(s)))
                .collect(),
            revision: 0,
        }),
        Err(e) => Err(e),
    }
}

pub(super) async fn get(host: &impl Host, input: Value) -> Result<Value, HostError> {
    let id = if let Some(session) = input["session_id"].as_str().filter(|v| !v.is_empty()) {
        session_zones(host, session).await?.1
    } else {
        decode::<GetZoneGrantsReq>(input)?.zone_id
    };
    encode(&resolve(host, &active(host).await?, &id).await?)
}
pub(super) async fn reset(host: &impl Host, r: ResetZoneReq) -> Result<Value, HostError> {
    let id = normalize(&r.zone_id);
    let previous = store::read(host, id).await?;
    let mut next = match &previous {
        Some(z) if z.zone_id == id => z.clone(),
        None if id == ROOT_ZONE_ID => root(),
        _ => return Err(invalid("Unknown zone")),
    };
    next.grants.clear();
    save(host, &mut next, previous.as_ref()).await?;
    Ok(Value::Null)
}

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const ROOT_ZONE_ID: &str = "root";
pub const SPECS_NAMESPACE: &str = "permissions_specs";
pub const ZONES_NAMESPACE: &str = "permissions_zones";
pub type Grants = BTreeMap<String, PermissionValue>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Copy)]
#[serde(rename_all = "snake_case")]
pub enum PermissionKind {
    Bool,
    Enum,
    Allowlist,
    Denylist,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Copy)]
#[serde(rename_all = "snake_case")]
pub enum PermissionEnforcement {
    ToolGate,
    Authority,
    Advisory,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", content = "items", rename_all = "snake_case")]
pub enum AllowlistValue {
    Unrestricted,
    List(BTreeSet<String>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum PermissionValue {
    Bool(bool),
    Enum(String),
    Allowlist(AllowlistValue),
    Denylist(BTreeSet<String>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionOption {
    pub value: String,
    pub label: String,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionSpec {
    #[serde(default)]
    pub scope: PermissionScope,
    pub id: String,
    pub plugin_id: String,
    pub group: String,
    pub label: String,
    #[serde(default)]
    pub description: String,
    pub kind: PermissionKind,
    #[serde(default)]
    pub options: Vec<PermissionOption>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isolated_default: Option<PermissionValue>,
    pub default_value: PermissionValue,
    pub enforcement: PermissionEnforcement,
    #[serde(default)]
    pub order: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionReq {
    pub spec_id: String,
    pub value: Option<PermissionValue>,
    pub item: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZoneGrants {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub inbound_grants: BTreeMap<String, Grants>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub named: bool,
    pub zone_id: String,
    pub parent_zone_id: Option<String>,
    #[serde(default)]
    pub grants: Grants,
    #[serde(default)]
    pub revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisterPermissionReq {
    pub plugin_id: String,
    pub spec: PermissionSpec,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnregisterPermissionPluginReq {
    pub plugin_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListPermissionSpecsRes {
    pub specs: Vec<PermissionSpec>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetZoneGrantsReq {
    #[serde(default)]
    pub zone_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetZoneGrantsRes {
    pub zone: ZoneGrants,
    pub parent_effective: Option<Grants>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetZoneGrantReq {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_zone_id: Option<String>,
    #[serde(default)]
    pub zone_id: String,
    pub spec_id: String,
    pub value: PermissionValue,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResetZoneReq {
    pub zone_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvaluatePermissionReq {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_zone_id: Option<String>,
    #[serde(default)]
    pub zone_id: String,
    pub session_id: Option<String>,
    pub spec_id: String,
    pub item: Option<String>,
    pub min_value: Option<PermissionValue>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvaluatePermissionRes {
    pub allowed: bool,
    pub requires_approval: bool,
    pub effective: Option<PermissionValue>,
    pub enforcement: Option<PermissionEnforcement>,
    pub revision: u64,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NarrowGrantsReq {
    pub zone_id: String,
    #[serde(default)]
    pub parent_zone_id: String,
    #[serde(default)]
    pub requested: Grants,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NarrowGrantsRes {
    pub zone: ZoneGrants,
}

impl PermissionReq {
    pub fn enabled(id: &str) -> Self {
        Self {
            spec_id: id.into(),
            value: None,
            item: None,
        }
    }
}

impl RegisterPermissionReq {
    pub fn with_scope(mut self, scope: PermissionScope) -> Self {
        self.spec.scope = scope;
        self
    }
    pub fn tool_gate(plugin: &str, group: &str, id: &str, label: &str, order: i32) -> Self {
        Self {
            plugin_id: plugin.into(),
            spec: PermissionSpec {
                scope: PermissionScope::Local,
                id: id.into(),
                plugin_id: plugin.into(),
                group: group.into(),
                label: label.into(),
                description: String::new(),
                kind: PermissionKind::Bool,
                options: vec![],
                isolated_default: None,
                default_value: PermissionValue::Bool(true),
                enforcement: PermissionEnforcement::ToolGate,
                order,
            },
        }
    }
}

pub fn value_matches_kind(kind: PermissionKind, value: &PermissionValue) -> bool {
    matches!(
        (kind, value),
        (PermissionKind::Bool, PermissionValue::Bool(_))
            | (PermissionKind::Enum, PermissionValue::Enum(_))
            | (PermissionKind::Allowlist, PermissionValue::Allowlist(_))
            | (PermissionKind::Denylist, PermissionValue::Denylist(_))
    )
}

pub fn meet(
    spec: &PermissionSpec,
    parent: &PermissionValue,
    requested: &PermissionValue,
) -> Result<PermissionValue, &'static str> {
    if !value_matches_kind(spec.kind, parent) {
        return Err("invalid permission kind");
    }
    Ok(match (parent, requested) {
        (PermissionValue::Bool(a), PermissionValue::Bool(b)) => PermissionValue::Bool(*a && *b),
        (PermissionValue::Enum(a), PermissionValue::Enum(b)) => {
            let rank = |v: &String| {
                spec.options
                    .iter()
                    .position(|o| &o.value == v)
                    .ok_or("invalid enum option")
            };
            PermissionValue::Enum(if rank(a)? <= rank(b)? { a } else { b }.clone())
        }
        (
            PermissionValue::Allowlist(AllowlistValue::Unrestricted),
            PermissionValue::Allowlist(x),
        )
        | (
            PermissionValue::Allowlist(x),
            PermissionValue::Allowlist(AllowlistValue::Unrestricted),
        ) => PermissionValue::Allowlist(x.clone()),
        (
            PermissionValue::Allowlist(AllowlistValue::List(a)),
            PermissionValue::Allowlist(AllowlistValue::List(b)),
        ) => PermissionValue::Allowlist(AllowlistValue::List(a & b)),
        (PermissionValue::Denylist(a), PermissionValue::Denylist(b)) => {
            PermissionValue::Denylist(a | b)
        }
        _ => return Err("invalid permission value"),
    })
}

pub fn is_at_most(
    spec: &PermissionSpec,
    candidate: &PermissionValue,
    ceiling: &PermissionValue,
) -> bool {
    meet(spec, ceiling, candidate).as_ref() == Ok(candidate)
}

pub fn meet_grants(
    specs: &[PermissionSpec],
    parent: &Grants,
    requested: &Grants,
) -> Result<Grants, String> {
    if let Some(id) = requested
        .keys()
        .find(|id| !specs.iter().any(|s| s.id == **id))
    {
        return Err(format!("unknown permission {id}"));
    }
    specs
        .iter()
        .map(|s| {
            let limit = parent.get(&s.id).unwrap_or(&s.default_value);
            let value = meet(s, limit, requested.get(&s.id).unwrap_or(limit))
                .map_err(|e| format!("{}: {e}", s.id))?;
            Ok((s.id.clone(), value))
        })
        .collect()
}

pub fn is_grants_at_most(specs: &[PermissionSpec], current: &Grants, approved: &Grants) -> bool {
    current.keys().all(|id| specs.iter().any(|s| s.id == *id))
        && specs.iter().all(|s| {
            let limit = approved.get(&s.id).unwrap_or(&s.default_value);
            is_at_most(s, current.get(&s.id).unwrap_or(&s.default_value), limit)
        })
}

pub fn evaluate_value(
    spec: &PermissionSpec,
    effective: &PermissionValue,
    req: &PermissionReq,
) -> bool {
    if spec.id != req.spec_id
        || !is_at_most(spec, effective, effective)
        || req
            .value
            .as_ref()
            .is_some_and(|v| !is_at_most(spec, v, effective))
    {
        return false;
    }
    match effective {
        PermissionValue::Bool(v) => *v,
        PermissionValue::Enum(_) => true,
        PermissionValue::Allowlist(AllowlistValue::Unrestricted) => true,
        PermissionValue::Allowlist(AllowlistValue::List(items)) => req
            .item
            .as_ref()
            .map_or(req.value.is_some(), |i| items.contains(i)),
        PermissionValue::Denylist(items) => req
            .item
            .as_ref()
            .map_or(items.is_empty() || req.value.is_some(), |i| {
                !items.contains(i)
            }),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListZonesRes {
    pub zones: Vec<ZoneGrants>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateZoneReq {
    #[serde(default = "default_true")]
    pub grant_parent_inbound: bool,
    pub zone_id: String,
    pub label: String,
    #[serde(default)]
    pub parent_zone_id: String,
    #[serde(default)]
    pub grants: Grants,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateZoneReq {
    pub zone_id: String,
    pub label: String,
    pub grants: Grants,
    pub expected_revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteZoneReq {
    pub zone_id: String,
    pub expected_revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectiveGrantsRes {
    pub grants: Grants,
    pub revision: u64,
}

pub type EffectiveGrantsReq = GetZoneGrantsReq;

pub fn valid_zone_id(id: &str) -> bool {
    (1..=32).contains(&id.len())
        && id.bytes().enumerate().all(|(i, b)| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || (i > 0 && matches!(b, b'-' | b'_'))
        })
}

pub fn allowlist_contains_ci(list: &AllowlistValue, item: &str) -> bool {
    match list {
        AllowlistValue::Unrestricted => true,
        AllowlistValue::List(items) => items.iter().any(|v| v.eq_ignore_ascii_case(item)),
    }
}
pub fn denylist_contains_ci(list: &BTreeSet<String>, item: &str) -> bool {
    list.iter().any(|v| v.eq_ignore_ascii_case(item))
}
pub fn prefix_allowlist_allows(list: &AllowlistValue, item: &str) -> bool {
    match list {
        AllowlistValue::Unrestricted => true,
        AllowlistValue::List(items) => items.iter().any(|v| !v.is_empty() && item.starts_with(v)),
    }
}
pub fn minimum_value(s: &PermissionSpec) -> PermissionValue {
    match s.kind {
        PermissionKind::Bool => PermissionValue::Bool(false),
        PermissionKind::Enum => PermissionValue::Enum(
            s.options
                .first()
                .map(|v| v.value.clone())
                .unwrap_or_default(),
        ),
        PermissionKind::Allowlist => {
            PermissionValue::Allowlist(AllowlistValue::List(Default::default()))
        }
        PermissionKind::Denylist => s
            .isolated_default
            .clone()
            .unwrap_or_else(|| s.default_value.clone()),
    }
}

pub const ANY_SOURCE_ZONE: &str = "*";
pub fn valid_source_zone_id(id: &str) -> bool {
    id == ANY_SOURCE_ZONE || valid_zone_id(id)
}
fn default_true() -> bool {
    true
}
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionScope {
    #[default]
    Local,
    CrossZone,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoveInboundZoneReq {
    pub zone_id: String,
    pub source_zone_id: String,
    pub expected_revision: Option<u64>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccessibleZonesReq {
    #[serde(default)]
    pub zone_id: String,
    pub session_id: Option<String>,
    pub spec_id: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccessibleZonesRes {
    pub zones: Vec<String>,
}

pub fn evaluate_inbound(
    spec: &PermissionSpec,
    caller_effective: &PermissionValue,
    target_zone: &ZoneGrants,
    named_caller: &str,
    req: &PermissionReq,
) -> EvaluatePermissionRes {
    let denied = |reason: &str| EvaluatePermissionRes {
        allowed: false,
        requires_approval: false,
        effective: Some(minimum_value(spec)),
        enforcement: Some(spec.enforcement),
        revision: target_zone.revision,
        reason: Some(reason.into()),
    };
    if spec.scope != PermissionScope::CrossZone {
        return denied("scope_not_cross_zone");
    }
    let Some(value) = target_zone
        .inbound_grants
        .get(named_caller)
        .or_else(|| target_zone.inbound_grants.get(ANY_SOURCE_ZONE))
        .and_then(|g| g.get(&spec.id))
    else {
        return denied("inbound_zone_denied");
    };
    let Ok(effective) = meet(spec, caller_effective, value) else {
        return denied("invalid_grant");
    };
    let allowed = evaluate_value(spec, &effective, req);
    EvaluatePermissionRes {
        allowed,
        requires_approval: false,
        effective: Some(effective),
        enforcement: Some(spec.enforcement),
        revision: target_zone.revision,
        reason: (!allowed).then(|| "permission_denied".into()),
    }
}

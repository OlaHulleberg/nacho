use crate::{host::*, store::*};
use nacho_contracts::{channels::can_access_zone, services, session::ROOT_ZONE_ID};
use serde_json::{Value, json};
#[derive(Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallerKind {
    #[default]
    Other,
    Orchestration,
}
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Actor {
    pub id: String,
    pub zone: String,
    pub target: String,
    pub label: Option<String>,
    pub all: bool,
    pub swarm: bool,
    #[serde(default)]
    pub caller: CallerKind,
}
pub fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default().trim()
}
async fn session(h: &impl Host, id: &str, remote: bool) -> Result<(String, Option<String>)> {
    if id.is_empty() || matches!(id, "system" | "user") || id.starts_with("ext:") {
        return Err(missing());
    }
    let data = h
        .call(services::SESSION, "get_session", json!({"id":id}))
        .await?;
    let mut row = data["session"].clone();
    if row.is_null() && remote && h.proxy() {
        row = h
            .call("channel_router", "lookup", json!({"id":id}))
            .await
            .map_err(|_| missing())?;
    }
    let zone = text(&row, "zone_id");
    if zone.is_empty() || text(&row, "id") != id {
        return Err(missing());
    }
    Ok((zone.into(), row["title"].as_str().map(String::from)))
}
async fn permission(h: &impl Host, a: &Actor, key: &str) -> bool {
    if a.id == "user" {
        return true;
    }
    let session = (!a.id.starts_with("ext:")).then_some(&a.id);
    let req = json!({"zone_id":a.zone,"session_id":session,"spec_id":format!("channels.{key}")});
    match h.call(services::PERMISSIONS, "evaluate", req).await {
        Ok(v) => v["allowed"] == true,
        Err(e) => {
            (e.code == "service_not_found"
                || e.code == "unknown_service"
                || e.message
                    .contains("service 'service.permissions' not found"))
                && a.zone == ROOT_ZONE_ID
        }
    }
}
fn external_zone(id: &str) -> Option<&str> {
    let (bridge, user) = id.strip_prefix("ext:")?.split_once(':')?;
    (nacho_contracts::permissions::valid_zone_id(bridge)
        && bridge != "root"
        && !user.is_empty()
        && !user.contains(':'))
    .then_some(bridge)
}
async fn identity(h: &impl Host, caller: Option<&str>, v: &Value) -> Result<Actor> {
    let sid = text(v, "session_id");
    let swarm = caller == Some("nacho.swarm");
    let kind = if caller == Some("nacho.orchestration") {
        CallerKind::Orchestration
    } else {
        CallerKind::Other
    };
    let (id, zone, label) = match caller {
        None | Some("nacho.ui.channels") => ("user".into(), "root".into(), None),
        Some("nacho.orchestration" | "nacho.swarm") if v["session_id"].is_null() => {
            ("user".into(), "root".into(), None)
        }
        Some("nacho.tools.core" | "nacho.orchestration" | "nacho.swarm") => {
            let (z, l) = session(h, sid, false).await?;
            (sid.into(), z, l)
        }
        Some(plugin) if sid.is_empty() => {
            let bridge = plugin.strip_prefix("nacho.bridge.").ok_or_else(denied)?;
            let user = text(v, "external_user");
            if user.is_empty()
                || user.contains(':')
                || !nacho_contracts::permissions::valid_zone_id(bridge)
                || bridge == "root"
            {
                return Err(denied());
            }
            (format!("ext:{bridge}:{user}"), bridge.into(), None)
        }
        _ => return Err(denied()),
    };
    Ok(Actor {
        id,
        zone,
        target: String::new(),
        label,
        all: false,
        swarm,
        caller: kind,
    })
}
pub async fn resolve(
    h: &impl Host,
    caller: Option<&str>,
    method: &str,
    v: &Value,
) -> Result<Actor> {
    let mut a = identity(h, caller, v).await?;
    let target = text(v, "zone_id");
    if !target.is_empty() && !can_access_zone(&a.zone, target) {
        return Err(missing());
    }
    let channel_zone = text(v, "channel_id").split_once(':').map(|x| x.0);
    a.target = if target.is_empty() {
        channel_zone.unwrap_or(&a.zone).into()
    } else {
        target.into()
    };
    if matches!(method, "dm" | "invite") {
        let id = text(v, "principal_id");
        let z = if let Some(bridge) = external_zone(id) {
            bridge.to_owned()
        } else if id == "user" {
            "root".into()
        } else {
            session(h, id, true).await?.0
        };
        if method == "dm" {
            a.target = z
        } else if z != a.target {
            return Err(missing());
        }
    }
    if !can_access_zone(&a.zone, &a.target)
        || a.target.is_empty()
        || a.target.contains(':')
        || channel_zone.is_some_and(|z| z != a.target)
    {
        return Err(missing());
    }
    if let Some(key) = crate::tools::gate(method, v)
        && !permission(h, &a, key).await
    {
        return Err(denied());
    }
    if matches!(method, "post" | "dm") && text(v, "body").contains('@') {
        a.all = permission(h, &a, "mention_all").await
    }
    Ok(a)
}

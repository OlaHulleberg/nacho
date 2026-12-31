use super::*;
use nacho_contracts::permissions::*;

const PATH: &str = "/internal/accessible-zones";
pub(super) fn handles(role: Role, path: &str) -> bool {
    role == Role::Ui && matches!(path, PATH | "/internal/named-zones")
}
fn identity(req: &Request) -> Result<(String, String), KernelError> {
    let header = |key: &str| {
        req.headers()
            .get(key)
            .map_err(worker_failure)?
            .filter(|v| !v.trim().is_empty())
            .ok_or_else(|| KernelError::plugin("thread_not_found", "Missing caller"))
    };
    Ok((header(CALLER_ZONE_HEADER)?, header(CALLER_SESSION_HEADER)?))
}

pub(super) async fn serve(kernel: &Kernel, req: &mut Request) -> Result<Response, KernelError> {
    if req.path() == "/internal/named-zones" {
        let value: Value = kernel
            .call_service(
                services::PERMISSIONS,
                "list_zones",
                Payload::json(&json!({}))?,
            )
            .await?
            .parse_json()?;
        return json_response(&value, 200);
    }
    if req.method() != worker::Method::Post {
        return not_found_response().map_err(worker_failure);
    }
    let (zone, _) = identity(req)?;
    let body: Value = read_json(req).await?;
    let spec = body["spec_id"].as_str().unwrap_or_default();
    let query = json!({"zone_id":zone,"spec_id":spec});
    let mut res: Value = kernel
        .call_service(
            services::PERMISSIONS,
            "accessible_zones",
            Payload::json(&query)?,
        )
        .await?
        .parse_json()?;
    if body["policy"] == true {
        let specs: ListPermissionSpecsRes = kernel
            .call_service(
                services::PERMISSIONS,
                "list_specs",
                Payload::json(&json!({}))?,
            )
            .await?
            .parse_json()?;
        let local: EvaluatePermissionRes = kernel
            .call_service(services::PERMISSIONS, "evaluate", Payload::json(&query)?)
            .await?
            .parse_json()?;
        res["spec"] = json!(specs.specs.into_iter().find(|s| s.id == spec));
        res["effective"] = json!(local.effective);
    }
    json_response(&res, 200)
}

pub(crate) async fn accessible(
    env: &Env,
    req: &Request,
    spec: &str,
) -> Result<Vec<String>, KernelError> {
    let (zone, sid) = identity(req)?;
    let res = channels_hub::post(
        env,
        UI_OBJECT,
        PATH,
        (&zone, &sid),
        &json!({"spec_id":spec}),
    )
    .await?;
    Ok(serde_json::from_value::<AccessibleZonesRes>(res)
        .map_err(json_failure)?
        .zones)
}

pub(crate) async fn allowed(
    state: &State,
    env: &Env,
    req: &Request,
    target: &str,
    spec: &str,
) -> bool {
    let Ok((zone, sid)) = identity(req) else {
        return false;
    };
    let query = json!({"spec_id":spec,"policy":true});
    let Ok(res) = channels_hub::post(env, UI_OBJECT, PATH, (&zone, &sid), &query).await else {
        return false;
    };
    if !res["zones"]
        .as_array()
        .is_some_and(|ids| ids.iter().any(|id| id == target))
    {
        return false;
    }
    if zone == target {
        return true;
    }
    let sql = state.storage().sql();
    if storage_do::refresh_zones(env, &sql).await.is_err() {
        return false;
    }
    let Ok(Some(record)) = storage_do::read_kv::<ZoneGrants>(&sql, ZONES_NAMESPACE, target) else {
        return false;
    };
    let (Ok(spec), Ok(value)) = (
        serde_json::from_value::<PermissionSpec>(res["spec"].clone()),
        serde_json::from_value(res["effective"].clone()),
    ) else {
        return false;
    };
    evaluate_inbound(
        &spec,
        &value,
        &record,
        &zone,
        &PermissionReq::enabled(&spec.id),
    )
    .allowed
}

use nacho_contracts::exec::CodeModeRunRes;
use nacho_contracts::llm::PermissionMode;
use nacho_contracts::permissions::{
    GetZoneGrantsRes, ListPermissionSpecsRes, ROOT_ZONE_ID, ZONES_NAMESPACE, ZoneGrants,
    is_grants_at_most,
};
use nacho_contracts::services;
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_json, decode};

pub(crate) const MAX_CODE_BYTES: usize = 32_768;

pub(crate) async fn mode(host: &impl Host, session: &str) -> Result<PermissionMode, HostError> {
    let checkpoint = host
        .call(
            services::SESSION,
            "get_checkpoint",
            json!({"session_id":session}),
        )
        .await?;
    let config = &checkpoint["checkpoint"]["model_config"];
    if !config.is_object() {
        return Err(HostError::new(
            "missing_permission_mode",
            "Cannot determine the owning thread's permission mode",
        ));
    }
    if !config["permission_mode"].is_null() {
        return decode(config["permission_mode"].clone());
    }
    let providers = host
        .call(services::PROVIDERS, "get_state", Value::Null)
        .await?;
    decode(providers["active_permission_mode"].clone())
}

pub(crate) async fn run(
    host: &impl Host,
    session: &str,
    code: &str,
    event: &Value,
    guard: Value,
) -> Result<(), HostError> {
    let call_id = format!(
        "{}:{}",
        guard["id"].as_str().unwrap_or_default(),
        event["id"].as_str().unwrap_or_default()
    );
    let request = json!({
        "session_id":session,
        "code":code,
        "language":"js",
        "invocation":{"external":true,"call_id":call_id},
        "timeout_ms":30_000,
        "bindings":{"event":event,"guard":guard}
    });
    let result: CodeModeRunRes = call_json(host, services::CODEMODE, "run", &request).await?;
    if let Some(approval) = result.pending {
        return Err(HostError::new("approval_pending", approval.summary));
    }
    if result.exit_code != 0 {
        return Err(HostError::new("code_error", result.stderr));
    }
    Ok(())
}

pub(crate) async fn snapshot_zone(
    host: &impl Host,
    session: &str,
) -> Result<Option<ZoneGrants>, HostError> {
    let key = json!({"namespace":ZONES_NAMESPACE,"key":session});
    let record: nacho_contracts::storage::KvGetRes =
        call_json(host, services::STORAGE, "kv_get", &key).await?;
    let zone = if record.value.is_some() {
        session
    } else {
        ROOT_ZONE_ID
    };
    match call_json::<_, _, GetZoneGrantsRes>(
        host,
        services::PERMISSIONS,
        "get_zone",
        &json!({"zone_id":zone}),
    )
    .await
    {
        Ok(res) => Ok(Some(res.zone)),
        Err(e)
            if zone == ROOT_ZONE_ID
                && matches!(e.code.as_str(), "service_not_found" | "unknown_service") =>
        {
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

pub(crate) async fn verify_zone_at_most(
    host: &impl Host,
    session: &str,
    approved: Option<&ZoneGrants>,
) -> Result<Option<ZoneGrants>, HostError> {
    let current = snapshot_zone(host, session).await?;
    let valid = match (current.as_ref(), approved) {
        (None, None) => true,
        (Some(zone), Some(approved)) => {
            let res: ListPermissionSpecsRes =
                call_json(host, services::PERMISSIONS, "list_specs", &Value::Null).await?;
            is_grants_at_most(&res.specs, &zone.grants, &approved.grants)
        }
        _ => false,
    };
    if valid {
        Ok(current)
    } else {
        Err(HostError::new(
            "permission_denied",
            "Thread permissions changed; renew approval",
        ))
    }
}

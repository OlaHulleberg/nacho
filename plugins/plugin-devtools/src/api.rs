use nacho_contracts::topics;
use nacho_contracts::ui::{UiActionReq, UiActionRes};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::host::{Host, HostError, decode, encode};
use crate::manifest::{ID, SERVICE};
use crate::permissions::{self, PermissionScope};
use crate::tools;
use crate::tools_ui;

pub(crate) async fn mount<H: Host>(host: &H) -> Result<(), HostError> {
    tools::sync_tools(host).await;
    tools_ui::restore_overrides(host).await;
    Ok(())
}

pub(crate) async fn unmount<H: Host>(host: &H) -> Result<(), HostError> {
    tools::unregister_tools(host).await;
    let _ = host
        .call(
            nacho_contracts::services::UI,
            "unregister_plugin",
            json!({ "plugin_id": ID }),
        )
        .await;
    Ok(())
}

pub(crate) async fn dispatch<H: Host>(
    host: &H,
    service: &str,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    if service != SERVICE {
        return Err(unknown(service, method));
    }
    match method {
        "get_permissions" => get_permissions(host).await,
        "set_permission" => set_permission(host, decode(input)?).await,
        "reset_overrides" => tools_ui::reset_overrides(host).await,
        "invoke_tool" => encode(&tools::invoke_tool(host, decode(input)?).await?),
        "ui_action" => encode(&ui_action(host, decode(input)?).await?),
        _ => Err(unknown(service, method)),
    }
}

async fn get_permissions<H: Host>(host: &H) -> Result<Value, HostError> {
    let policy = permissions::load(host).await;
    encode(&permissions::snapshot(&policy))
}

#[derive(Debug, Deserialize)]
struct SetPermissionReq {
    scope: String,
    enabled: bool,
}

async fn set_permission<H: Host>(
    host: &H,
    req: SetPermissionReq,
) -> Result<Value, HostError> {
    let scope = PermissionScope::parse(&req.scope).ok_or_else(|| {
        HostError::new("invalid_scope", format!("unknown permission scope {}", req.scope))
    })?;
    let mut policy = permissions::load(host).await;
    policy.set(scope, req.enabled);
    permissions::save(host, &policy).await?;
    tools::sync_tools(host).await;
    let _ = host
        .emit(topics::UI_UPDATED, json!({ "kind": "devtools_permissions" }))
        .await;
    encode(&permissions::snapshot(&policy))
}

async fn ui_action<H: Host>(host: &H, req: UiActionReq) -> Result<UiActionRes, HostError> {
    match req.action_id.as_str() {
        "toggle_scope" => toggle_scope_action(host, &req.payload).await,
        "reset_overrides" => {
            let data = tools_ui::reset_overrides(host).await?;
            Ok(UiActionRes {
                ok: true,
                message: Some("Live UI overrides cleared.".to_owned()),
                data,
            })
        }
        other => Ok(UiActionRes {
            ok: false,
            message: Some(format!("unsupported devtools action {other}")),
            data: Value::Null,
        }),
    }
}

async fn toggle_scope_action<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let Some(scope_raw) = payload.get("scope").and_then(Value::as_str) else {
        return Ok(UiActionRes {
            ok: false,
            message: Some("missing scope".to_owned()),
            data: Value::Null,
        });
    };
    let Some(scope) = PermissionScope::parse(scope_raw) else {
        return Ok(UiActionRes {
            ok: false,
            message: Some(format!("unknown scope {scope_raw}")),
            data: Value::Null,
        });
    };
    let mut policy = permissions::load(host).await;
    let next = payload
        .get("enabled")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| !policy.allows(scope));
    policy.set(scope, next);
    permissions::save(host, &policy).await?;
    tools::sync_tools(host).await;
    let _ = host
        .emit(topics::UI_UPDATED, json!({ "kind": "devtools_permissions" }))
        .await;
    Ok(UiActionRes {
        ok: true,
        message: None,
        data: encode(&permissions::snapshot(&policy))?,
    })
}

fn unknown(service: &str, method: &str) -> HostError {
    HostError::new(
        "unknown_method",
        format!("unsupported call {service}.{method}"),
    )
}

use super::{Edit, ledger, rpc};
use crate::worker_app::{json_failure, json_response};
use nacho_contracts::services;
use nacho_kernel::{Kernel, KernelError, Payload};
use serde_json::{Value, json};
use worker::{Response, SqlStorage};

pub(super) const HOST: &str = "service.acp_host.boat";
const PROXY_UPDATES: &str = "service.update_provider.acp_proxy";
const HARNESS_UPDATES: &str = "service.update_provider.harnesses";
const ACP_UI: &str = "service.ui.acp_remote";
const SANDBOX_UI: &str = "service.ui.sandboxes";

pub(crate) fn blocked(service: &str, method: &str, input: &Value, pool: bool) -> bool {
    match service {
        services::STORAGE => matches!(
            input["namespace"].as_str(),
            Some(
                "boat_lifecycle"
                    | "acp_host_boat"
                    | "sandbox_boat"
                    | "acp_remote"
                    | "sandbox_registry"
                    | "runtime_pool_v1"
                    | "sandbox_usage"
                    | "runtimes"
            )
        ),
        HOST | ACP_UI | SANDBOX_UI | services::RUNTIMES | PROXY_UPDATES | HARNESS_UPDATES => true,
        "service.sandbox.boat" => !matches!(
            method,
            "exec" | "sleep" | "changes" | "status" | "probe_usage" | "release_workspace"
        ),
        services::ACP_REMOTE => {
            method != "list" && (pool || !matches!(method, "cancel_session" | "delete_session"))
        }
        services::SANDBOXES => {
            method != "list" && (!pool || !matches!(method, "select" | "record_usage"))
        }
        _ => false,
    }
}

fn allowed(service: &str, method: &str) -> bool {
    match service {
        services::ACP_REMOTE => matches!(
            method,
            "list"
                | "check_health"
                | "sleep_host"
                | "cancel_session"
                | "auth_status"
                | "start_auth"
                | "poll_auth"
                | "submit_auth"
                | "cancel_auth"
                | "set_auth_key"
                | "logout_auth"
                | "install_harness"
                | "list_integrations"
                | "connect_integration_key"
                | "start_integration_oauth"
                | "disconnect_integration"
                | "refresh_models"
                | "list_models"
                | "check_versions"
                | "update_harness"
                | "update_all_harnesses"
                | "dismiss_update"
                | "sync_stale_status"
                | "read_usage_limits"
                | "set_host_enabled"
                | "set_config"
                | "set_mcp_base_url"
        ),
        services::SANDBOXES => matches!(
            method,
            "list" | "set_strategy" | "set_budget" | "reset_usage" | "probe_usage"
        ),
        PROXY_UPDATES => matches!(method, "list" | "check" | "apply"),
        HARNESS_UPDATES => matches!(method, "list" | "check" | "apply" | "dismiss"),
        ACP_UI | SANDBOX_UI => matches!(method, "render_ui" | "ui_action"),
        "service.sandbox.boat" => matches!(method, "inventory" | "lifecycle_gc"),
        HOST => matches!(
            method,
            "ui_action"
                | "sleep_now"
                | "sleep"
                | "set_field"
                | "refresh"
                | "inventory"
                | "save_saved_snapshot"
                | "restore_saved_snapshot"
        ),
        _ => false,
    }
}

pub(super) fn edit(input: &Value) -> bool {
    matches!(
        input["method"].as_str(),
        Some(
            "set_host_enabled"
                | "set_config"
                | "set_strategy"
                | "set_budget"
                | "set_mcp_base_url"
                | "set_field"
                | "restore_saved_snapshot"
                | "lifecycle_gc"
                | "ui_action"
        )
    )
}

fn disabled(mut ids: Vec<String>, id: &Value, enabled: &Value) -> Result<Vec<String>, KernelError> {
    let id = id.as_str().filter(|s| !s.is_empty()).ok_or_else(invalid)?;
    ids.retain(|s| s != id);
    if !enabled.as_bool().ok_or_else(invalid)? {
        ids.push(id.into());
    }
    Ok(ids)
}

fn invalid() -> KernelError {
    KernelError::plugin("pool", "Invalid policy edit")
}

fn patch(
    sql: &SqlStorage,
    service: &str,
    method: &str,
    input: &Value,
) -> Result<Option<Value>, KernelError> {
    let cfg: nacho_contracts::acp_remote::AcpRemoteConfig =
        ledger::read(sql, ledger::ACP)?.unwrap_or_default();
    let payload = &input["payload"];
    let action = input["action_id"].as_str().unwrap_or_default();
    let change = match (service, method, action) {
        (services::ACP_REMOTE, "set_host_enabled", _) => {
            json!({"disabled_hosts":disabled(cfg.disabled_hosts,&input["host_id"],&input["enabled"])?})
        }
        (services::ACP_REMOTE, "set_config", _)
            if input.get("static_http").is_none()
                && input.get("custom_harnesses").is_none()
                && input.get("mcp_public_base_url").is_none() =>
        {
            input.clone()
        }
        (ACP_UI, "ui_action", "select_host") => json!({"active_host_id":payload["host_id"]}),
        (ACP_UI, "ui_action", "set_idle_timeout") => {
            json!({"idle_timeout_secs":payload["idle_timeout_secs"]})
        }
        (ACP_UI, "ui_action", "toggle_harness") => {
            json!({"disabled_harnesses":disabled(cfg.disabled_harnesses,&payload["harness_id"],&payload["enabled"])?})
        }
        (services::SANDBOXES, "set_strategy", _) => input.clone(),
        (services::SANDBOXES, "set_budget", _) => {
            json!({"budgets":{(input["provider_id"].as_str().ok_or_else(invalid)?):input["budget"]}})
        }
        (SANDBOX_UI, "ui_action", "set_strategy") => json!({"strategy":payload["strategy"]}),
        (SANDBOX_UI, "ui_action", "pin_provider") => {
            json!({"strategy":"manual","pinned_provider_id":payload["provider_id"]})
        }
        _ => return Ok(None),
    };
    Ok(Some(change))
}

pub(super) async fn manage(
    kernel: &Kernel,
    sql: &SqlStorage,
    request: Value,
) -> Result<Response, KernelError> {
    let service = request["service"].as_str().unwrap_or_default();
    let method = request["method"].as_str().unwrap_or_default();
    let input = &request["input"];
    if !allowed(service, method) {
        return json_response(&json!({"error":"unsupported_pool_operation"}), 403);
    }
    if service == HOST && (input["field"] == "api_key" || input["payload"]["field"] == "api_key") {
        return json_response(&json!({"error":"configure_worker_secret"}), 400);
    }
    if edit(&request) {
        let expected_revision = request["expected_revision"].as_u64().ok_or_else(invalid)?;
        let operation_id = request["operation_id"]
            .as_str()
            .ok_or_else(invalid)?
            .to_owned();
        if let Some(value) = patch(sql, service, method, input)? {
            let edit = Edit {
                expected_revision,
                operation_id,
                patch: serde_json::from_value(value).map_err(json_failure)?,
            };
            if !edit.patch.valid() {
                return Err(invalid());
            }
            let response = rpc::apply(sql, kernel, edit)?;
            if response.status_code() != 200 {
                return Ok(response);
            }
            return respond(kernel, &request, json!({"ok":true,"data":null})).await;
        }
        if expected_revision != ledger::revision(sql)? {
            return json_response(&json!({"error":"revision_conflict"}), 409);
        }
    }
    let mut value: Value = kernel
        .call_service(service, method, Payload::json(input)?)
        .await?
        .parse_json()?;
    if service == services::SANDBOXES
        && method == "list"
        && let Some(providers) = value["providers"].as_array_mut()
    {
        for view in providers
            .iter_mut()
            .filter(|view| view["provider"]["id"] == "boat")
        {
            view["provider"]["config_fields"] = json!([]);
            view["provider"]["actions"] = json!([]);
            if view["provider"]["readiness"] != "ready" {
                view["provider"]["status_detail"] =
                    "Configure the BOAT_API_KEY Worker secret".into();
            }
        }
    }
    if method == "check_health" {
        value["endpoint_url"] = Value::Null;
    }
    respond(kernel, &request, value).await
}

async fn respond(kernel: &Kernel, request: &Value, result: Value) -> Result<Response, KernelError> {
    if request["include_acp_projection"] == true
        && matches!(
            request["service"].as_str(),
            Some(services::ACP_REMOTE | ACP_UI | HARNESS_UPDATES)
        )
    {
        let input = Payload::json(&json!({"include_catalogs":true}))?;
        let projection: Value = kernel
            .call_service(services::ACP_REMOTE, "list", input)
            .await?
            .parse_json()?;
        return json_response(&json!({"result":result,"acp_projection":projection}), 200);
    }
    json_response(&result, 200)
}

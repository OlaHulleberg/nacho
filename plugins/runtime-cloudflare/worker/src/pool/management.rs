use super::updates::{self, HARNESS_UPDATES, PROXY_UPDATES};
use super::{Edit, Runtime, ledger, rpc};
use crate::alarm::Owner;
use crate::worker_app::{json_failure, json_response};
use nacho_contracts::services;
use nacho_kernel::{Kernel, KernelError, Payload};
use serde_json::{Value, json};
use worker::{Response, SqlStorage};

pub(super) use super::access::HOST;
use super::access::{ACP_UI, SANDBOX_UI, allowed, include_acp_projection, public_result};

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
                | "set_machine_type"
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
    runtime: &Runtime<'_>,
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
    let kernel = runtime.kernel;
    let sql = runtime.state.storage().sql();
    if edit(&request) {
        let expected_revision = request["expected_revision"].as_u64().ok_or_else(invalid)?;
        let operation_id = request["operation_id"]
            .as_str()
            .ok_or_else(invalid)?
            .to_owned();
        if let Some(value) = patch(&sql, service, method, input)? {
            let edit = Edit {
                expected_revision,
                operation_id,
                patch: serde_json::from_value(value).map_err(json_failure)?,
            };
            if !edit.patch.valid() {
                return Err(invalid());
            }
            let response = rpc::apply(&sql, kernel, edit)?;
            if response.status_code() != 200 {
                return Ok(response);
            }
            return respond(kernel, &request, json!({"ok":true,"data":null})).await;
        }
        if expected_revision != ledger::revision(&sql)? {
            return json_response(&json!({"error":"revision_conflict"}), 409);
        }
    }
    let mut value = invoke_pool(runtime, &sql, service, method, input).await?;
    sanitize_sandboxes(service, method, &mut value);
    respond(kernel, &request, public_result(service, method, value)).await
}

fn sanitize_sandboxes(service: &str, method: &str, value: &mut Value) {
    if service != services::SANDBOXES || method != "list" {
        return;
    }
    let Some(providers) = value["providers"].as_array_mut() else {
        return;
    };
    for view in providers
        .iter_mut()
        .filter(|view| view["provider"]["id"] == "boat")
    {
        view["provider"]["config_fields"] = json!([]);
        view["provider"]["actions"] = json!([]);
        if view["provider"]["readiness"] != "ready" {
            view["provider"]["status_detail"] = "Configure the BOAT_API_KEY Worker secret".into();
        }
    }
}

async fn invoke_pool(
    runtime: &Runtime<'_>,
    sql: &SqlStorage,
    service: &str,
    method: &str,
    input: &Value,
) -> Result<Value, KernelError> {
    if matches!(service, PROXY_UPDATES | HARNESS_UPDATES) && method == "set_policy" {
        return runtime
            .updates
            .set_policy(service, input.clone(), sql, runtime.env)
            .await;
    }
    if matches!(method, "force_pause_update" | "cancel_update") {
        return updates::pause::Context::from_runtime(runtime)
            .control(method)
            .await;
    }
    if matches!(service, PROXY_UPDATES | HARNESS_UPDATES)
        && (method == "check" || input["background"] == true && method == "apply")
    {
        return background(runtime, sql, service, method, input).await;
    }
    if updates::manual_target(service, method, input).is_some() {
        return runtime
            .updates
            .run_manual(runtime, service, method, input.clone())
            .await;
    }
    let mut value = invoke_managed(runtime.kernel, runtime.owner, service, method, input).await?;
    if matches!(service, PROXY_UPDATES | HARNESS_UPDATES) && method == "list" {
        add_conflicts(runtime, service, &mut value);
        value = runtime.updates.overlay_list(service, value, sql);
    }
    if matches!(service, PROXY_UPDATES | HARNESS_UPDATES) && method == "dismiss" {
        crate::account::notify_pool_changed(runtime.env).await;
    }
    Ok(value)
}

async fn invoke_managed(
    kernel: &Kernel,
    owner: &Owner,
    service: &str,
    method: &str,
    input: &Value,
) -> Result<Value, KernelError> {
    let ticket = if service == services::ACP_REMOTE && method == "complete" {
        owner.hold_turn().await.ok()
    } else {
        None
    };
    let outcome = kernel
        .call_service(service, method, Payload::json(input)?)
        .await;
    if let Some(ticket) = ticket {
        owner.release_turn(ticket).await;
    }
    outcome?.parse_json()
}

async fn respond(kernel: &Kernel, request: &Value, result: Value) -> Result<Response, KernelError> {
    let service = request["service"].as_str().unwrap_or_default();
    let method = request["method"].as_str().unwrap_or_default();
    if include_acp_projection(service, method, request["include_acp_projection"] == true) {
        let input = Payload::json(&json!({"include_catalogs":true}))?;
        let projection: Value = kernel
            .call_service(services::ACP_REMOTE, "list", input)
            .await?
            .parse_json()?;
        return json_response(&json!({"result":result,"acp_projection":projection}), 200);
    }
    json_response(&result, 200)
}

fn add_conflicts(runtime: &Runtime<'_>, service: &str, value: &mut Value) {
    if let Some(items) = value.as_array_mut() {
        for item in items {
            if let Some(target) = updates::manual_target(service, "apply", item) {
                item["conflicting_turns"] = json!(
                    runtime
                        .turn_gate
                        .conflicting_turns(&target, updates::pause::now())
                        .len()
                );
            }
        }
    }
}

async fn background(
    runtime: &Runtime<'_>,
    sql: &SqlStorage,
    service: &str,
    method: &str,
    input: &Value,
) -> Result<Value, KernelError> {
    let target = updates::manual_target(service, "apply", input).ok_or_else(invalid)?;
    if !runtime
        .turn_gate
        .conflicting_turns(&target, updates::pause::now())
        .is_empty()
        || updates::current(sql)?.is_some()
        || runtime.updates.is_busy()
    {
        return Ok(json!({"ok":true,"outcome":"deferred_busy"}));
    }
    let result = invoke_managed(runtime.kernel, runtime.owner, service, method, input).await;
    if result.is_ok() {
        crate::account::notify_pool_changed(runtime.env).await;
    }
    result
}

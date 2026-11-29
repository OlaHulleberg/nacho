use std::collections::BTreeSet;

use nacho_contracts::services;
use nacho_contracts::tools::{InvokeToolReq, InvokeToolRes, ListToolsRes, RegisterToolReq};
use nacho_contracts::topics;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::builtin;
use crate::execute;
use crate::host::{Host, HostError, decode, encode};
use crate::store::{self, StoredTool};

pub(crate) async fn dispatch<H: Host>(
    host: &H,
    service: &str,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    if service != services::TOOLS {
        return Err(unknown(service, method));
    }
    match method {
        "list_defs" => list_defs(host).await,
        "register_tool" => register_tool(host, decode(input)?).await,
        "unregister_plugin" => unregister_plugin(host, decode(input)?).await,
        "invoke" => invoke(host, decode(input)?).await,
        _ => Err(unknown(service, method)),
    }
}

async fn list_defs<H: Host>(host: &H) -> Result<Value, HostError> {
    let mut tools = builtin::definitions();
    if !has_shell_service(host).await {
        tools.retain(|tool| tool.name != builtin::RUN_COMMAND);
    }
    let mut names: BTreeSet<String> = tools.iter().map(|tool| tool.name.clone()).collect();
    for stored in store::list_tools(host).await {
        if names.insert(stored.def.name.clone()) {
            tools.push(stored.def);
        }
    }
    encode(&ListToolsRes { tools })
}

#[derive(Deserialize)]
struct KernelServicesRes {
    #[serde(default)]
    active_services: Vec<String>,
}

async fn has_shell_service<H: Host>(host: &H) -> bool {
    let Ok(value) = host
        .call(services::KERNEL_CONTROL, "status", Value::Null)
        .await
    else {
        return true;
    };
    let Ok(status) = serde_json::from_value::<KernelServicesRes>(value) else {
        return true;
    };
    status
        .active_services
        .iter()
        .any(|service| service == services::SHELL_LOCAL || service == services::EXEC)
}

async fn register_tool<H: Host>(host: &H, request: RegisterToolReq) -> Result<Value, HostError> {
    let stored = StoredTool {
        plugin_id: request.plugin_id.clone(),
        service: request.service,
        def: request.def,
    };
    store::put_tool(host, &stored).await?;
    emit_ui(host, "register_tool", Some(&request.plugin_id)).await;
    Ok(Value::Null)
}

#[derive(Debug, Deserialize)]
struct UnregisterReq {
    plugin_id: String,
}

async fn unregister_plugin<H: Host>(host: &H, request: UnregisterReq) -> Result<Value, HostError> {
    store::delete_plugin(host, &request.plugin_id).await?;
    emit_ui(host, "unregister_plugin", Some(&request.plugin_id)).await;
    Ok(Value::Null)
}

async fn invoke<H: Host>(host: &H, request: InvokeToolReq) -> Result<Value, HostError> {
    let result: InvokeToolRes = match execute::dispatch_tool(host, &request).await {
        Ok(response) => response,
        Err(error) => execute::failure(error.message),
    };
    encode(&result)
}

async fn emit_ui<H: Host>(host: &H, action: &str, plugin_id: Option<&str>) {
    let payload = json!({
        "area": "tools",
        "action": action,
        "plugin_id": plugin_id
    });
    let _ = host.emit(topics::UI_UPDATED, payload).await;
}

fn unknown(service: &str, method: &str) -> HostError {
    HostError::new(
        "unknown_method",
        format!("unsupported call {service}.{method}"),
    )
}

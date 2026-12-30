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
        "list_defs" => {
            list_defs(
                host,
                if input.is_null() {
                    Default::default()
                } else {
                    decode(input)?
                },
            )
            .await
        }
        "register_tool" => register_tool(host, decode(input)?).await,
        "unregister_plugin" => unregister_plugin(host, decode(input)?).await,
        "set_disabled_builtins" => set_disabled_builtins(host, decode(input)?).await,
        "invoke" => invoke(host, decode(input)?).await,
        "read_attachment" => execute::outputs::download(host, decode(input)?).await,
        "change_attachment_refs" => {
            execute::outputs::retention::change(host, decode(input)?).await?;
            Ok(json!({"ok":true}))
        }
        _ => Err(unknown(service, method)),
    }
}

async fn list_defs<H: Host>(
    host: &H,
    req: nacho_contracts::tools::ListToolsReq,
) -> Result<Value, HostError> {
    let mut tools = builtin::definitions();
    if !has_shell_service(host).await {
        tools.retain(|tool| tool.name != builtin::RUN_COMMAND);
    }
    let registered = store::list_tools(host).await;
    let disabled = store::disabled_builtins(host).await;
    tools.retain(|tool| {
        !(disabled.contains(&tool.name) && registered.iter().any(|r| r.def.name == tool.name))
    });
    let session = req.session_id.as_deref().unwrap_or_default();
    let mut names: BTreeSet<String> = tools.iter().map(|tool| tool.name.clone()).collect();
    let mut visible = Vec::new();
    for def in tools {
        if permission_allowed(host, session, builtin::permission(&def.name).as_ref()).await {
            visible.push(def)
        }
    }
    for stored in registered {
        if names.insert(stored.def.name.clone())
            && permission_allowed(
                host,
                session,
                builtin::permission(&stored.def.name).as_ref(),
            )
            .await
            && permission_allowed(host, session, stored.required_permission.as_ref()).await
        {
            visible.push(stored.def);
        }
    }
    encode(&ListToolsRes { tools: visible })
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
        required_permission: request.required_permission,
    };
    store::put_tool(host, &stored).await?;
    emit_ui(host, "register_tool", Some(&request.plugin_id)).await;
    Ok(Value::Null)
}

#[derive(Debug, Deserialize)]
struct DisabledBuiltinsReq {
    names: Vec<String>,
}

async fn set_disabled_builtins<H: Host>(
    host: &H,
    request: DisabledBuiltinsReq,
) -> Result<Value, HostError> {
    let known = builtin::definitions();
    if let Some(unknown) = request
        .names
        .iter()
        .find(|name| !known.iter().any(|tool| &tool.name == *name))
    {
        return Err(HostError::new(
            "invalid_input",
            format!("'{unknown}' is not a built-in tool"),
        ));
    }
    store::set_disabled_builtins(host, &request.names).await?;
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

pub(crate) async fn mount(host: &impl Host) {
    builtin::register(host).await
}

pub(crate) async fn permission_allowed(
    host: &impl Host,
    session: &str,
    perm: Option<&nacho_contracts::permissions::PermissionReq>,
) -> bool {
    let Some(p) = perm else { return true };
    let query = json!({"session_id":session,"spec_id":p.spec_id,"min_value":p.value,"item":p.item});
    match host.call(services::PERMISSIONS, "evaluate", query).await {
        Ok(res) => res["allowed"] == true,
        Err(e)
            if matches!(e.code.as_str(), "unknown_service" | "service_not_found")
                || e.message
                    .contains(&format!("service '{}' not found", services::PERMISSIONS)) =>
        {
            if session.is_empty() {
                return true;
            }
            let Ok(meta) = host
                .call(services::SESSION, "get_session", json!({"id":session}))
                .await
            else {
                return false;
            };
            if meta["session"]["zone_id"] != "root" {
                return false;
            }
            let key =
                json!({"namespace":nacho_contracts::permissions::ZONES_NAMESPACE,"key":session});
            host.call(services::STORAGE, "kv_get", key)
                .await
                .is_ok_and(|v| v.get("value").is_some_and(Value::is_null))
        }
        Err(_) => false,
    }
}

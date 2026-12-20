use nacho_contracts::runtime::{RegisterRuntimeReq, RuntimeReadiness, RuntimeTarget};
use nacho_contracts::services;
use serde_json::Value;

use crate::host::{Host, HostError, call_void};
use crate::manifest::{ID, RUNTIME_ID, SERVICE};

pub(crate) async fn mount<H: Host>(host: &H) -> Result<(), HostError> {
    let request = RegisterRuntimeReq { target: target() };
    let _ = call_void(host, services::RUNTIMES, "register", &request).await;
    Ok(())
}

#[cfg(feature = "native")]
pub(crate) async fn unmount<H: Host>(host: &H) -> Result<(), HostError> {
    let request = nacho_contracts::runtime::UnregisterRuntimeReq {
        id: RUNTIME_ID.to_owned(),
    };
    let _ = call_void(host, services::RUNTIMES, "unregister", &request).await;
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
        "run_turn" => forward(host, "run_turn", input).await,
        "resume" => forward(host, "resume", input).await,
        "steer" => forward(host, "steer", input).await,
        "followups_read" | "followups_apply" => forward(host, method, input).await,
        "cancel_turn" => forward(host, "cancel_turn", input).await,
        "turn_status" => forward(host, "turn_status", input).await,
        _ => Err(unknown(service, method)),
    }
}

async fn forward<H: Host>(host: &H, method: &str, input: Value) -> Result<Value, HostError> {
    host.call(services::LOOP, method, input).await
}

fn target() -> RuntimeTarget {
    RuntimeTarget {
        id: RUNTIME_ID.to_owned(),
        plugin_id: ID.to_owned(),
        service: SERVICE.to_owned(),
        label: "This machine".to_owned(),
        icon: "laptop".to_owned(),
        description: "Direct files, shell and Git".to_owned(),
        connection_id: Some("local".to_owned()),
        priority: 50,
        enabled: true,
        readiness: RuntimeReadiness::Ready,
        status_detail: None,
        connect_action: None,
        connect_label: None,
        disconnect_action: None,
        deploy_plan: None,
        inventory: None,
        capabilities: Vec::new(),
    }
}

fn unknown(service: &str, method: &str) -> HostError {
    HostError::new(
        "unknown_method",
        format!("unsupported call {service}.{method}"),
    )
}
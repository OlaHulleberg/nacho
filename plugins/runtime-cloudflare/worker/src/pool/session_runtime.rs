use nacho_contracts::runtime::RuntimeReadiness;
use nacho_kernel::KernelError;
use serde_json::{Value, json};

pub(crate) const RUNTIME_ID: &str = "cloudflare";

pub(crate) fn list_runtimes() -> Value {
    json!({
        "runtimes": [{
            "id": RUNTIME_ID,
            "plugin_id": "nacho.runtime.cloudflare",
            "service": "service.runtime.cloudflare",
            "label": "Cloud",
            "icon": "cloud",
            "description": "Remote durable threads with cloud sandboxes and agents",
            "connection_id": "cloudflare",
            "priority": 100,
            "enabled": true,
            "readiness": RuntimeReadiness::Ready,
            "status_detail": "Connected",
            "connect_action": "preview_deploy",
            "connect_label": "Review & deploy",
            "disconnect_action": "sign_out"
        }],
        "default_runtime_id": RUNTIME_ID
    })
}

fn session_id(input: &Value) -> Result<&str, KernelError> {
    input
        .get("session_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| KernelError::plugin("invalid_request", "missing session_id"))
}

pub(crate) fn get_thread_runtime(input: &Value) -> Result<Value, KernelError> {
    let session_id = session_id(input)?;
    Ok(json!({
        "session_id": session_id,
        "runtime_id": RUNTIME_ID
    }))
}

pub(crate) fn set_thread_runtime(input: &Value) -> Result<Value, KernelError> {
    let _ = session_id(input)?;
    let runtime_id = input
        .get("runtime_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| KernelError::plugin("invalid_request", "missing runtime_id"))?;
    if runtime_id != RUNTIME_ID {
        return Err(KernelError::plugin(
            "runtime_unavailable",
            format!("Runtime `{runtime_id}` is unavailable on this cloud session"),
        ));
    }
    Ok(Value::Null)
}

pub(crate) fn list_thread_runtimes() -> Value {
    json!({ "assignments": {} })
}

pub(crate) fn augment_acp_grant(grant: &mut Value, session_id: &str, root_session_id: &str) {
    if !session_id.trim().is_empty()
        && !root_session_id.trim().is_empty()
        && root_session_id != session_id
    {
        grant["root_session_id"] = json!(root_session_id);
    }
}

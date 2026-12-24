use nacho_contracts::exec::CodeModeRunRes;
use nacho_contracts::llm::PermissionMode;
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

use super::*;
use nacho_boat_client::cloud::{Pool, ProbeMode};

pub(crate) const PROBE_REFRESH_TOPIC: &str = "sandbox_boat.cloud_probe_refresh";

pub(super) fn operation<'a>(method: &'a str, input: &Value) -> Option<&'a str> {
    match method {
        "exec" | "status" | "sleep" | "changes" | "read_bytes" | "release_workspace"
        | "inspect_workspace" | "reconcile_workspace" | "inventory"
        | "lifecycle_gc" | "probe_usage" | "set_machine_type" => Some(method),
        "ui_action" if input["action_id"] == "set_machine_type" => Some("set_machine_type"),
        _ => None,
    }
}

pub(super) async fn operation_pool(host: &impl Host) -> Result<Option<Pool>, HostError> {
    Pool::for_operation(host, services::SANDBOXES, load_or_default_config(host)).await
}

pub(super) async fn forward(
    host: &impl Host,
    pool: Pool,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    let payload = match method {
        "inventory" | "probe_usage" => Value::Null,
        "set_machine_type" => {
            let field = input.get("payload").unwrap_or(&input);
            json!({"machine_type":field["machine_type"]})
        }
        _ => input,
    };
    let result = pool.call(host, SERVICE, method, payload).await?;
    if method == "set_machine_type" && result["ok"] == true {
        refresh_registration(host, ProbeMode::Fresh).await?;
    }
    Ok(result)
}

pub(super) async fn apply_readiness(
    host: &impl Host,
    provider: &mut SandboxProvider,
    mode: ProbeMode,
) {
    let refresh = (mode == ProbeMode::Boot).then_some((ID, PROBE_REFRESH_TOPIC));
    let Some(remote) =
        Pool::ready_descriptor_with_mode(host, services::SANDBOXES, mode, refresh).await
    else {
        return;
    };
    provider.readiness = SandboxReadiness::Ready;
    provider.instance_spec = remote["instance_spec"].as_str().map(str::to_owned);
    provider.status_detail = Some(match &provider.instance_spec {
        Some(spec) => format!("Connected via Cloud · {spec}"),
        None => "Connected via Cloud".to_owned(),
    });
    if let Ok(rate_card) = decode(remote["rate_card"].clone()) {
        provider.rate_card = rate_card;
    }
    provider.config_fields.clear();
    provider.actions.clear();
}

pub(crate) mod updates;

use crate::api::{load_config, post_json};
use crate::host::{Host, HostError};
use crate::{provision, sync};
use serde_json::{Value, json};

pub(crate) async fn operation<H: Host>(host: &H, mut input: Value) -> Result<Value, HostError> {
    let config = load_config(host).await?;
    if !config.managed_pool() {
        return Err(HostError::new(
            "pool_unavailable",
            "Update the selected Worker to enable cloud pool management.",
        ));
    }
    let base = config.worker_url.trim_end_matches('/');
    let method = input["method"].as_str().unwrap_or_default();
    if let Some(items) = updates::route(host, &config, &input).await? {
        return Ok(items);
    }
    let action = input["input"]["action_id"].as_str().unwrap_or(method);
    if (lifecycle_method(method) || lifecycle_method(action))
        && !crate::release::probe(host, &config)
            .await
            .is_some_and(|obs| obs.boat_inventory())
    {
        return Err(crate::release::unavailable());
    }
    if matches!(
        method,
        "import_sync" | "export_sync" | "import_config" | "export_config"
    ) {
        return Err(HostError::new(
            "unknown_method",
            "Unsupported pool operation",
        ));
    }
    if matches!(
        method,
        "set_host_enabled"
            | "set_config"
            | "set_strategy"
            | "set_budget"
            | "set_mcp_base_url"
            | "set_field"
            | "restore_saved_snapshot"
            | "lifecycle_gc"
            | "ui_action"
    ) {
        let projection: Value =
            sync::get_json(host, &config, &format!("{base}/pool/projection")).await?;
        input["expected_revision"] = projection["revision"].clone();
        input["operation_id"] = json!(provision::generate_token()?);
    }
    post_json(host, &config, &format!("{base}/pool/manage"), &input)
        .await
        .map_err(|err| {
            HostError::new(
                "pool_management",
                format!("Cloud pool operation failed: {}", err.message),
            )
        })
}

fn lifecycle_method(method: &str) -> bool {
    matches!(
        method,
        "inventory" | "lifecycle_gc" | "save_saved_snapshot" | "restore_saved_snapshot"
    )
}

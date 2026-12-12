use crate::api::{load_config, post_json};
use crate::host::{Host, HostError};
use crate::{provision, sync};
use serde_json::{Value, json};

pub(crate) async fn operation<H: Host>(host: &H, mut input: Value) -> Result<Value, HostError> {
    let config = load_config(host).await?;
    if input["method"] == "legacy_sync_allowed" {
        return Ok(json!(!config.managed_pool() && config.observed.is_some()));
    }
    if !config.managed_pool() {
        return Err(HostError::new(
            "pool_unavailable",
            "Update the selected Worker to enable cloud pool management.",
        ));
    }
    let base = config.worker_url.trim_end_matches('/');
    let method = input["method"].as_str().unwrap_or_default();
    if matches!(
        method,
        "set_host_enabled"
            | "set_config"
            | "set_strategy"
            | "set_budget"
            | "set_mcp_base_url"
            | "set_field"
    ) || method == "ui_action"
    {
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

pub(crate) async fn isolate_legacy_binding<H: Host>(
    host: &H,
    config: &crate::api::CloudflareConfig,
) -> Result<(), HostError> {
    let fingerprint = format!("acp_pool_sync_fp:v4:{}", config.worker_url);
    if config.managed_pool()
        && crate::store::get::<String, _>(host, crate::manifest::NAMESPACE, &fingerprint)
            .await?
            .is_some()
    {
        crate::store::put(host, "runtimes", "separate_local_acp", &true).await?;
    }
    Ok(())
}

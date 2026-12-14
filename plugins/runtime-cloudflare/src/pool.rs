pub(crate) mod updates;

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::api::{CloudflareConfig, http_status_error, load_config, post_json_raw};
use crate::host::{Host, HostError};
use crate::manifest::NAMESPACE;
use crate::{provision, store, sync};

const REVISION_KEY: &str = "pool_revision";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct CachedRevision {
    worker_url: String,
    account: String,
    #[serde(default)]
    account_id: Option<String>,
    revision: u64,
}

impl CachedRevision {
    fn for_config(config: &CloudflareConfig, revision: u64) -> Self {
        Self {
            worker_url: config.worker_url.trim_end_matches('/').to_owned(),
            account: config.account.clone(),
            account_id: config.account_id.clone(),
            revision,
        }
    }

    fn matches(&self, config: &CloudflareConfig) -> bool {
        self.worker_url == config.worker_url.trim_end_matches('/')
            && self.account == config.account
            && self.account_id == config.account_id
    }
}

enum ManageOutcome {
    Ok(Value, Option<u64>),
    Conflict(HostError),
    Failed(HostError),
}

pub(crate) async fn clear_cached_revision<H: Host>(host: &H) {
    store::delete(host, NAMESPACE, REVISION_KEY).await;
}

async fn load_cached_revision<H: Host>(host: &H, config: &CloudflareConfig) -> Option<u64> {
    store::get::<CachedRevision, _>(host, NAMESPACE, REVISION_KEY)
        .await
        .ok()
        .flatten()
        .filter(|entry| entry.matches(config))
        .map(|entry| entry.revision)
}

async fn save_cached_revision<H: Host>(host: &H, config: &CloudflareConfig, revision: u64) {
    let entry = CachedRevision::for_config(config, revision);
    let _ = store::put(host, NAMESPACE, REVISION_KEY, &entry).await;
}

async fn fetch_projection_revision<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    base: &str,
) -> Result<u64, HostError> {
    let projection: Value =
        sync::get_json(host, config, &format!("{base}/pool/projection")).await?;
    let revision = projection["revision"].as_u64().ok_or_else(|| {
        HostError::new("pool_management", "Cloud pool projection missing revision")
    })?;
    save_cached_revision(host, config, revision).await;
    Ok(revision)
}

fn response_revision(headers: &BTreeMap<String, String>, body: &Value) -> Option<u64> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case("x-pool-revision"))
        .and_then(|(_, val)| val.trim().parse::<u64>().ok())
        .or_else(|| body.get("pool_revision").and_then(Value::as_u64))
        .or_else(|| body.get("revision").and_then(Value::as_u64))
}

fn is_edit_method(method: &str) -> bool {
    matches!(
        method,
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
}

fn next_revision(input: &Value, used: u64) -> u64 {
    let advances = match input["method"].as_str().unwrap_or_default() {
        "set_host_enabled" | "set_config" | "set_strategy" | "set_budget" | "set_mcp_base_url" => {
            true
        }
        "ui_action" => matches!(
            input["input"]["action_id"].as_str().unwrap_or_default(),
            "select_host"
                | "set_idle_timeout"
                | "toggle_harness"
                | "set_strategy"
                | "pin_provider"
                | "toggle_enabled"
                | "toggle_overage"
                | "set_safety_margin"
        ),
        _ => false,
    };
    if advances {
        used.saturating_add(1)
    } else {
        used
    }
}

fn prepare_edit(input: &mut Value, revision: u64) -> Result<(), HostError> {
    input["expected_revision"] = json!(revision);
    input["operation_id"] = json!(provision::generate_token()?);
    Ok(())
}

fn pool_error(err: HostError) -> HostError {
    HostError::new(
        "pool_management",
        format!("Cloud pool operation failed: {}", err.message),
    )
}

async fn send_manage<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    url: &str,
    input: &Value,
) -> ManageOutcome {
    let response = match post_json_raw(host, config, url, input).await {
        Ok(response) => response,
        Err(err) => return ManageOutcome::Failed(err),
    };
    if response.status == 409 {
        return ManageOutcome::Conflict(http_status_error(url, response.status, &response.body));
    }
    if !(200..300).contains(&response.status) {
        return ManageOutcome::Failed(http_status_error(url, response.status, &response.body));
    }
    match serde_json::from_str::<Value>(&response.body) {
        Ok(body) => {
            let rev = response_revision(&response.headers, &body);
            ManageOutcome::Ok(body, rev)
        }
        Err(error) => ManageOutcome::Failed(HostError::new("cloudflare_decode", error.to_string())),
    }
}

async fn manage_edit<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    base: &str,
    mut input: Value,
) -> Result<Value, HostError> {
    let url = format!("{base}/pool/manage");
    let revision = match load_cached_revision(host, config).await {
        Some(rev) => rev,
        None => fetch_projection_revision(host, config, base).await?,
    };
    prepare_edit(&mut input, revision)?;
    match send_manage(host, config, &url, &input).await {
        ManageOutcome::Ok(body, rev) => {
            let next = rev.unwrap_or_else(|| next_revision(&input, revision));
            save_cached_revision(host, config, next).await;
            Ok(body)
        }
        ManageOutcome::Conflict(_) => retry_edit_after_conflict(host, config, base, input).await,
        ManageOutcome::Failed(err) => Err(pool_error(err)),
    }
}

async fn retry_edit_after_conflict<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    base: &str,
    mut input: Value,
) -> Result<Value, HostError> {
    let url = format!("{base}/pool/manage");
    let fresh = fetch_projection_revision(host, config, base).await?;
    prepare_edit(&mut input, fresh)?;
    match send_manage(host, config, &url, &input).await {
        ManageOutcome::Ok(body, rev) => {
            let next = rev.unwrap_or_else(|| next_revision(&input, fresh));
            save_cached_revision(host, config, next).await;
            Ok(body)
        }
        ManageOutcome::Conflict(err) => {
            clear_cached_revision(host).await;
            Err(pool_error(err))
        }
        ManageOutcome::Failed(err) => Err(pool_error(err)),
    }
}

async fn manage_read<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    base: &str,
    input: Value,
) -> Result<Value, HostError> {
    let url = format!("{base}/pool/manage");
    match send_manage(host, config, &url, &input).await {
        ManageOutcome::Ok(body, rev) => {
            if let Some(rev) = rev {
                save_cached_revision(host, config, rev).await;
            }
            Ok(body)
        }
        ManageOutcome::Conflict(err) | ManageOutcome::Failed(err) => Err(pool_error(err)),
    }
}

pub(crate) async fn operation<H: Host>(host: &H, input: Value) -> Result<Value, HostError> {
    let config = load_config(host).await?;
    if input["require_enrollment"] == true && config.device_id.is_none() {
        return Err(HostError::new("pool_unavailable", "Device is not enrolled."));
    }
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
    if is_edit_method(method) {
        return manage_edit(host, &config, base, input).await;
    }
    manage_read(host, &config, base, input).await
}

fn lifecycle_method(method: &str) -> bool {
    matches!(
        method,
        "inventory" | "lifecycle_gc" | "save_saved_snapshot" | "restore_saved_snapshot"
    )
}

mod discovery;
mod enrollment;
pub(crate) use discovery::sync_capable;
pub(crate) use enrollment::finish;

use crate::api::{self, CloudflareConfig};
use crate::cli::{self, Command};
use crate::host::{Host, HostError, call_json};
use crate::manifest::{CONFIG_KEY, NAMESPACE, RUNTIME_ID};
use crate::{profile_sync, provision, store};
pub(crate) use discovery::require_absent;
use nacho_contracts::{
    http::{HttpRequest, HttpResponse},
    services,
};
use serde_json::{Value, json};

pub(crate) async fn sign_in(host: &impl Host) -> Result<Value, HostError> {
    Ok(discovery::discover(host, &Value::Null, true)
        .await?
        .status())
}

fn invalid() -> HostError {
    HostError::new("cloudflare_sync", "Invalid account sync data.")
}

fn account_id(c: &CloudflareConfig) -> Result<&str, HostError> {
    c.account_id
        .as_deref()
        .filter(|id| id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(invalid)
}

pub(crate) async fn send(
    host: &impl Host,
    c: &CloudflareConfig,
    path: &str,
    body: Option<Value>,
) -> Result<HttpResponse, HostError> {
    let mut headers = api::auth_headers(c);
    if body.is_some() {
        headers.insert("content-type".into(), "application/json".into());
    }
    let req = HttpRequest {
        url: format!("{}{path}", c.worker_url.trim_end_matches('/')),
        method: if body.is_some() { "POST" } else { "GET" }.into(),
        headers,
        body: body.map(|v| v.to_string()),
        timeout_ms: Some(20_000),
    };
    call_json(host, services::HTTP, "request", &req)
        .await
        .map_err(|_| HostError::new("network", "Worker request failed."))
}

pub(crate) async fn request(
    host: &impl Host,
    c: &CloudflareConfig,
    path: &str,
    body: Option<Value>,
) -> Result<Value, HostError> {
    let response = send(host, c, path, body).await?;
    let value = serde_json::from_str::<Value>(&response.body);
    match response.status {
        200 => value.map_err(|_| invalid()),
        409 if value.is_ok_and(|v| v["error"] == "hydrate_required") => Err(HostError::new(
            "hydrate_required",
            "Device needs hydration.",
        )),
        status => Err(HostError::new(
            "cloudflare_sync",
            format!("Worker returned HTTP {status}."),
        )),
    }
}

fn query(text: &str) -> String {
    text.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() {
                char::from(b).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

async fn secret(host: &impl Host, input: &Value) -> Result<Value, HostError> {
    let name = input["name"]
        .as_str()
        .filter(|s| *s == "BOAT_API_KEY")
        .ok_or_else(invalid)?;
    let value = input["value"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(invalid)?;
    let saved = api::load_config(host).await?;
    let verified = discovery::discover(host, input, false).await?.config;
    if !discovery::sync_capable(&verified) || verified.worker_url != saved.worker_url {
        return Err(invalid());
    }
    cli::run(host, account_id(&verified)?, Command::Secret(name, value)).await?;
    emit_pool_updated(host).await?;
    Ok(json!({"ok":true}))
}

pub(crate) async fn emit_pool_updated(host: &impl Host) -> Result<(), HostError> {
    let data = json!({"kind":"runtime","id":RUNTIME_ID,"pool_changed":true});
    host.emit(nacho_contracts::topics::UI_UPDATED, data).await
}

pub(crate) async fn dispatch(
    host: &impl Host,
    method: &str,
    input: &Value,
) -> Result<Option<Value>, HostError> {
    let result = match method {
        "discover_account" | "check_account" => {
            match discovery::discover(host, input, method == "discover_account").await {
                Ok(found) => found.status(),
                Err(err) => {
                    let kind = match err.code.as_str() {
                        "auth" | "permission" | "foreign_worker" => &err.code,
                        _ => "network",
                    };
                    json!({"status":"Error","kind":kind,"message":err.message,"no_changes_made":true})
                }
            }
        }
        "deploy_new_account" => enrollment::connect(host, input, true).await?,
        "enroll_existing_account" => enrollment::connect(host, input, false).await?,
        "set_worker_secret" => secret(host, input).await?,
        "sync_now" => profile_sync::run(host, &api::load_config(host).await?).await?,
        "create_pair_code" | "list_devices" | "revoke_device" | "search_threads" => {
            let c = api::load_config(host).await?;
            let (path, body) = match method {
                "create_pair_code" => ("/sync/pair-code".into(), Some(json!({}))),
                "list_devices" => ("/sync/devices".into(), None),
                "revoke_device" => (
                    "/sync/devices/revoke".into(),
                    Some(json!({"device_id":input["device_id"]})),
                ),
                _ => (
                    format!(
                        "/sync/search?q={}",
                        query(input["q"].as_str().ok_or_else(invalid)?)
                    ),
                    None,
                ),
            };
            let mut response = request(host, &c, &path, body).await?;
            if method == "create_pair_code" {
                response["worker_url"] = json!(c.worker_url);
                response["deployment_id"] = json!(c.deployment_id.or(c.account_id));
            }
            response
        }
        _ => return Ok(None),
    };
    Ok(Some(result))
}

mod adopt;
pub(crate) use adopt::adopt_device;
mod devices;
mod discovery;
mod enrollment;
mod pairing;
pub(crate) use enrollment::{connect, connect_auto};
pub(crate) use pairing::show_pairing_qr;

use crate::api::{self, CloudflareConfig};
use crate::cli::{self, Command};
use crate::host::{Host, HostError, call_json};
use crate::manifest::RUNTIME_ID;
use crate::{profile_sync, provision};
pub(crate) use discovery::require_absent;

pub(crate) async fn probe_existing(host: &impl Host) -> Option<CloudflareConfig> {
    discovery::discover(host, &Value::Null, false)
        .await
        .ok()
        .map(|found| found.config)
        .filter(|config| config.worker_api > 0)
}
use nacho_contracts::{
    http::{HttpRequest, HttpResponse},
    services,
};
use serde_json::{Value, json};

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
    if path == "/sync/devices" {
        headers.insert("cache-control".into(), "no-cache".into());
    }
    if body.is_some() {
        headers.insert("content-type".into(), "application/json".into());
    }
    if path == "/sync/devices" && c.device_id.is_none() && let Some(token) = &c.api_token {
        headers.insert("authorization".into(), format!("Bearer {token}"));
    }
    let req = HttpRequest {
        url: format!("{}{path}", c.worker_url.trim_end_matches('/')),
        method: if body.is_some() { "POST" } else { "GET" }.into(),
        headers,
        body: body.map(|v| v.to_string()),
        timeout_ms: Some(20_000),
    };
    let response: HttpResponse = call_json(host, services::HTTP, "request", &req)
        .await
        .map_err(|_| HostError::new("network", "Worker request failed."))?;
    if path != "/sync/enroll" {
        api::report_http_status(host, c, response.status).await;
    }
    Ok(response)
}

fn unauthorized() -> HostError {
    HostError::new("device_unauthorized", "Device access expired or revoked (HTTP 401).")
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
        401 => Err(unauthorized()),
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
        "sync_now" => profile_sync::sync_now(host, &api::load_config(host).await?).await?,
        "list_devices" => devices::list(host, input).await?,
        "revoke_device" => devices::revoke(host, input).await?,
        "search_threads" => {
            let c = api::load_config(host).await?;
            let query = query(input["q"].as_str().ok_or_else(invalid)?);
            request(host, &c, &format!("/sync/search?q={query}"), None).await?
        }
        _ => return Ok(None),
    };
    Ok(Some(result))
}

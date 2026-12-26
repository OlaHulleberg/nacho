use super::*;
use crate::identity;
use crate::release::{self, Observation};

pub(super) const NAME: &str = "nacho-host-cf";

pub(super) fn unchanged(kind: &str, message: &str) -> HostError {
    HostError::new(kind, format!("{message} No changes were made."))
}

fn foreign() -> HostError {
    unchanged(
        "foreign_worker",
        "Could not verify this Worker as a Nacho deployment.",
    )
}

fn network() -> HostError {
    unchanged("network", "Could not reach the Worker.")
}

fn worker_result(output: &str) -> Result<Value, HostError> {
    let mut value: Value = serde_json::from_str(output).map_err(|_| network())?;
    if value["success"] == false {
        return Err(foreign());
    }
    Ok(value.get_mut("result").map(Value::take).unwrap_or(value))
}

async fn lookup(host: &impl Host, id: &str) -> Result<Option<Value>, HostError> {
    let output = match cli::run(host, id, Command::GetWorker).await {
        Ok(output) => output,
        Err(err) if err.code == "absent" => return Ok(None),
        Err(err) => return Err(unchanged(&err.code, &err.message)),
    };
    let worker = worker_result(&output)?;
    if worker["name"] != NAME {
        return Err(foreign());
    }
    Ok(Some(worker))
}

pub(crate) async fn require_absent(host: &impl Host, id: &str) -> Result<(), HostError> {
    if lookup(host, id).await?.is_some() {
        return Err(unchanged(
            "existing_worker",
            "A Worker already exists. Enroll this device instead.",
        ));
    }
    Ok(())
}

pub(super) struct Discovery {
    pub config: CloudflareConfig,
    pub summary: Value,
}

pub(crate) fn sync_capable(config: &CloudflareConfig) -> bool {
    config.worker_api >= provision::REQUIRED_WORKER_API
        && config
            .observed
            .as_ref()
            .is_some_and(|obs| obs.capabilities.iter().any(|cap| cap == "account_sync_v1"))
}

impl Discovery {
    pub fn status(&self) -> Value {
        let c = &self.config;
        let mut result = json!({"account":c.account,"account_id":c.account_id,"worker_name":NAME,
            "worker_url":c.worker_url,"status":"NewAccount"});
        if c.worker_api > 0 {
            result["status"] = json!("ExistingAccount");
            result["worker_api"] = json!(c.worker_api);
            result["has_account_sync"] = json!(sync_capable(c));
            result["needs_upgrade"] = json!(!sync_capable(c));
            result["summary"] = self.summary.clone();
        }
        result
    }
}

fn url(worker: &Value) -> Option<String> {
    let subdomain = &worker["subdomain"];
    if subdomain["enabled"] == false {
        return None;
    }
    let name = subdomain
        .as_str()
        .map(|sub| format!("https://{NAME}.{sub}.workers.dev"));
    let mut urls = [
        worker["worker_url"].as_str(),
        worker["url"].as_str(),
        subdomain["url"].as_str(),
        name.as_deref(),
    ]
    .into_iter()
    .flatten();
    let first = urls.next()?;
    let url = provision::workers_url(first)?;
    let same = |value: &str| value.strip_suffix('/').unwrap_or(value) == url;
    (same(first) && urls.all(same) && !url.contains(".-") && !url.contains("-.")).then_some(url)
}

async fn metadata(host: &impl Host, id: &str, command: Command<'_>) -> Result<Value, HostError> {
    let data = cli::run(host, id, command)
        .await
        .map_err(|_| unchanged("permission", "Could not read Worker settings."))?;
    worker_result(&data)
}

async fn deployed_version(host: &impl Host, id: &str) -> Result<Value, HostError> {
    let list = metadata(host, id, Command::Deployments).await?;
    let versions = list["deployments"][0]["versions"]
        .as_array()
        .ok_or_else(foreign)?;
    let [active] = versions.as_slice() else {
        return Err(foreign());
    };
    let version = active["version_id"].as_str().ok_or_else(foreign)?;
    if active["percentage"].as_f64() != Some(100.0)
        || !version.split('-').map(str::len).eq([8, 4, 4, 4, 12])
        || !version.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
    {
        return Err(foreign());
    }
    let result = metadata(host, id, Command::WorkerVersion(version)).await?;
    if result["id"] != version {
        return Err(foreign());
    }
    Ok(result)
}

fn bindings(worker: &Value) -> Result<bool, HostError> {
    let rows = worker["bindings"].as_array().ok_or_else(foreign)?;
    if !rows
        .iter()
        .any(|r| r["name"] == "NACHO_SESSION" && r["class_name"] == "NachoSessionDo")
    {
        return Err(foreign());
    }
    Ok(rows
        .iter()
        .any(|r| r["name"] == "NACHO_STORAGE" && r["bucket_name"] == "nacho-storage"))
}

pub(super) async fn verified_worker(
    host: &impl Host,
    id: &str,
) -> Result<Option<(String, bool)>, HostError> {
    let Some(mut worker) = lookup(host, id).await? else {
        return Ok(None);
    };
    let origin = url(&worker).ok_or_else(foreign)?;
    if !worker["bindings"].is_array() {
        worker = deployed_version(host, id).await?;
    }
    Ok(Some((origin, bindings(&worker)?)))
}

pub(super) async fn authenticated_health(
    host: &impl Host,
    c: &CloudflareConfig,
) -> Result<Observation, HostError> {
    let req = release::health_request(c, 20_000).ok_or_else(foreign)?;
    let response: HttpResponse = call_json(host, services::HTTP, "request", &req)
        .await
        .map_err(|_| network())?;
    api::report_http_status(host, c, response.status).await;
    match response.status {
        401 => {
            return Err(unchanged(
                "auth",
                "Worker authentication failed. Reconnect this desktop.",
            ));
        }
        403 => return Err(unchanged("permission", "Worker access denied.")),
        500.. => return Err(network()),
        _ => {}
    }
    release::parse_health(response).ok_or_else(foreign)
}

async fn observe(host: &impl Host, c: &mut CloudflareConfig) -> Result<Value, HostError> {
    if c.enrolled() {
        c.observe(authenticated_health(host, c).await?);
        if !sync_capable(c) {
            return Err(foreign());
        }
        return profile_sync::summary(host, c).await;
    }
    let response = send(host, c, "/sync/enroll", Some(json!({})))
        .await
        .map_err(|_| network())?;
    let error: Value = serde_json::from_str(&response.body).map_err(|_| foreign())?;
    if response.status != 400 || error["error"] != "invalid_request" {
        return Err(foreign());
    }
    c.observe(Observation {
        worker_api: provision::REQUIRED_WORKER_API,
        capabilities: vec!["account_sync_v1".into()],
        release: None,
        observed_at_ms: release::now_ms(),
        highest_sequence: 0,
        manifest_digest: None,
    });
    Ok(Value::Null)
}

pub(super) async fn discover(
    host: &impl Host,
    input: &Value,
    interactive: bool,
) -> Result<Discovery, HostError> {
    let saved = api::stored_config(host).await?;
    if interactive && saved.is_none() && input["switch_account"] == true {
        cli::run(host, "", Command::Login)
            .await
            .map_err(|err| unchanged("auth", &err.message))?;
    }
    let account = identity::resolve(host, saved.as_ref(), interactive)
        .await
        .map_err(|err| unchanged("auth", &err.message))?;
    if input["account_id"]
        .as_str()
        .is_some_and(|id| id != account.id)
    {
        return Err(unchanged("auth", "Cloudflare account changed."));
    }
    let mut config = CloudflareConfig {
        account: account.name,
        account_id: Some(account.id.clone()),
        deployment_id: Some(account.id.clone()),
        worker_url: String::new(),
        device_id: None,
        api_token: None,
        r2: None,
        worker_api: 0,
        observed: None,
        available: None,
        channel: release::default_channel(),
    };
    let Some((origin, r2)) = verified_worker(host, &account.id).await? else {
        return Ok(Discovery {
            config,
            summary: Value::Null,
        });
    };
    config.worker_url = origin;
    if let Some(old) = saved.filter(|old| old.enrolled() && old.worker_url == config.worker_url) {
        config = old;
        config.account_id = Some(account.id.clone());
        config.deployment_id.get_or_insert(account.id);
    }
    config.r2 = Some(r2);
    let summary = observe(host, &mut config).await?;
    Ok(Discovery { config, summary })
}

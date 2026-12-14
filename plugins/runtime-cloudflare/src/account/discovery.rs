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

async fn lookup(host: &impl Host, id: &str) -> Result<Option<Value>, HostError> {
    let output = match cli::run(host, id, Command::GetWorker).await {
        Ok(output) => output,
        Err(err) if err.code == "absent" => return Ok(None),
        Err(err) => return Err(unchanged(&err.code, &err.message)),
    };
    let value: Value = serde_json::from_str(&output).map_err(|_| network())?;
    let worker = value.get("result").unwrap_or(&value);
    if value["success"] == false || worker["name"] != NAME {
        return Err(foreign());
    }
    Ok(Some(worker.clone()))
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
    config.worker_api >= 6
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
    let name = worker["subdomain"]
        .as_str()
        .map(|sub| format!("https://{NAME}.{sub}.workers.dev"));
    let url = worker["worker_url"]
        .as_str()
        .or(worker["url"].as_str())
        .or(name.as_deref())?;
    provision::workers_url(url)
}

async fn metadata(host: &impl Host, id: &str) -> Result<Value, HostError> {
    let data = cli::run(host, id, Command::Metadata)
        .await
        .map_err(|_| unchanged("permission", "Could not read Worker settings."))?;
    serde_json::from_str(&data).map_err(|_| foreign())
}

fn bindings(worker: &Value) -> Result<bool, HostError> {
    let rows = worker["bindings"].as_array().ok_or_else(foreign)?;
    if !rows
        .iter()
        .any(|r| r["name"] == "NACHO_SESSION" && r["class_name"] == "NachoSessionDo")
        || !rows
            .iter()
            .any(|r| r["name"] == "NACHO_API_TOKEN" && r["type"] == "secret_text")
    {
        return Err(foreign());
    }
    Ok(rows
        .iter()
        .any(|r| r["name"] == "NACHO_STORAGE" && r["bucket_name"] == "nacho-storage"))
}

async fn private_health(
    host: &impl Host,
    c: &mut CloudflareConfig,
    worker: &Value,
) -> Result<Observation, HostError> {
    let extra;
    let settings = if worker["bindings"].is_array() {
        worker
    } else {
        extra = metadata(host, account_id(c)?).await?;
        if url(&extra).as_ref() != Some(&c.worker_url) {
            return Err(foreign());
        }
        &extra
    };
    c.r2 = Some(bindings(settings)?);
    let response = send(host, c, "/sync/enroll", Some(json!({})))
        .await
        .map_err(|_| network())?;
    let error: Value = serde_json::from_str(&response.body).map_err(|_| foreign())?;
    let (worker_api, capabilities) = match (response.status, error["error"].as_str()) {
        (400, Some("invalid_request")) => (6, vec!["account_sync_v1".into()]),
        (401, Some("unauthorized")) => (5, vec![]),
        _ => return Err(foreign()),
    };
    Ok(Observation {
        worker_api,
        capabilities,
        release: None,
        observed_at_ms: release::now_ms(),
        highest_sequence: 0,
        manifest_digest: None,
    })
}

async fn observe(
    host: &impl Host,
    c: &mut CloudflareConfig,
    worker: &Value,
) -> Result<Value, HostError> {
    let response = send(host, c, "/health", None)
        .await
        .map_err(|_| network())?;
    let data: Value = serde_json::from_str(&response.body).unwrap_or_default();
    let observation = match response.status {
        401 if c.api_token.is_none() && data["error"] == "unauthorized" => {
            private_health(host, c, worker).await?
        }
        401 => return Err(unchanged("auth", "Worker authentication failed.")),
        403 => return Err(unchanged("permission", "Worker access denied.")),
        500.. => return Err(network()),
        _ => release::parse_health(response)
            .filter(recognized)
            .ok_or_else(foreign)?,
    };
    c.observe(observation);
    if data["summary"].is_null() && sync_capable(c) && c.api_token.is_some() {
        return profile_sync::summary(host, c).await;
    }
    Ok(data["summary"].clone())
}

fn recognized(obs: &Observation) -> bool {
    obs.release
        .as_ref()
        .is_some_and(|release| release.tag == release::default_channel())
        || obs.capabilities.iter().any(|s| {
            matches!(
                s.as_str(),
                "pool_revisions_v1" | "boat_inventory_v1" | "account_sync_v1"
            )
        })
}

pub(super) async fn discover(
    host: &impl Host,
    input: &Value,
    interactive: bool,
) -> Result<Discovery, HostError> {
    let saved = store::get::<CloudflareConfig, _>(host, NAMESPACE, CONFIG_KEY).await?;
    if interactive && saved.is_none() && input["switch_account"] == true {
        cli::run(host, "", Command::Login).await.map_err(|err| unchanged("auth", &err.message))?;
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
    let Some(mut worker) = lookup(host, &account.id).await? else {
        return Ok(Discovery {
            config,
            summary: Value::Null,
        });
    };
    if url(&worker).is_none() {
        worker = metadata(host, &account.id).await?;
        bindings(&worker)?;
    }
    config.worker_url = url(&worker).ok_or_else(foreign)?;
    config.r2 = worker["r2"].as_bool().or_else(|| bindings(&worker).ok());
    if let Some(old) = saved.filter(|old| old.worker_url == config.worker_url) {
        config = old;
        config.account_id = Some(account.id.clone());
        config.deployment_id = Some(account.id);
    }
    let summary = observe(host, &mut config, &worker).await?;
    Ok(Discovery { config, summary })
}

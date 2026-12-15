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
    {
        return Err(foreign());
    }
    Ok(rows
        .iter()
        .any(|r| r["name"] == "NACHO_STORAGE" && r["bucket_name"] == "nacho-storage"))
}

async fn observe(host: &impl Host, c: &mut CloudflareConfig) -> Result<Value, HostError> {
    if c.enrolled() {
        let response = send(host, c, "/health", None)
            .await
            .map_err(|_| network())?;
        match response.status {
            401 => return Err(unchanged("auth", "Worker authentication failed.")),
            403 => return Err(unchanged("permission", "Worker access denied.")),
            500.. => return Err(network()),
            _ => {}
        }
        c.observe(release::parse_health(response).ok_or_else(foreign)?);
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
    if url(&worker).is_none() || !worker["bindings"].is_array() {
        let settings = metadata(host, &account.id).await?;
        if url(&worker).is_some_and(|expected| url(&settings) != Some(expected)) {
            return Err(foreign());
        }
        worker = settings;
    }
    config.worker_url = url(&worker).ok_or_else(foreign)?;
    if let Some(old) = saved.filter(|old| old.enrolled() && old.worker_url == config.worker_url) {
        config = old;
        config.account_id = Some(account.id.clone());
        config.deployment_id.get_or_insert(account.id);
    }
    config.r2 = Some(bindings(&worker)?);
    let summary = observe(host, &mut config).await?;
    Ok(Discovery { config, summary })
}

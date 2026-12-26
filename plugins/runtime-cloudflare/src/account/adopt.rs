use super::*;
use crate::release;

fn invalid_device() -> HostError {
    HostError::new("invalid_device", "Invalid device credentials.")
}

fn valid_label(label: &str) -> bool {
    (1..=63).contains(&label.len())
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn origin(raw: &str) -> Result<(String, String), HostError> {
    let normalized = raw.to_ascii_lowercase();
    let url = normalized.strip_suffix('/').unwrap_or(&normalized);
    let authority = url.strip_prefix("https://").ok_or_else(invalid_device)?;
    let domain = match authority.split_once(':') {
        Some((name, port))
            if port.bytes().all(|b| b.is_ascii_digit())
                && port.parse::<u16>().is_ok_and(|p| p > 0) =>
        {
            name
        }
        Some(_) => return Err(invalid_device()),
        None => authority,
    };
    let (_, suffix) = domain.rsplit_once('.').ok_or_else(invalid_device)?;
    if domain.len() > 253
        || !domain.split('.').all(valid_label)
        || matches!(suffix, "internal" | "localhost")
        || !suffix.starts_with(|c: char| c.is_ascii_alphabetic())
    {
        return Err(invalid_device());
    }
    Ok((domain.into(), url.into()))
}

fn credentials(input: Value) -> Result<CloudflareConfig, HostError> {
    #[derive(serde::Deserialize)]
    struct Input {
        worker_url: String,
        api_token: String,
        device_id: Option<String>,
    }
    let Input {
        worker_url,
        api_token,
        device_id,
    } = serde_json::from_value(input).map_err(|_| invalid_device())?;
    let (account, worker_url) = origin(&worker_url)?;
    if !api_token
        .strip_prefix("ndev_")
        .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        || device_id
            .as_deref()
            .is_some_and(|id| !devices::valid_device_id(id))
    {
        return Err(invalid_device());
    }
    Ok(CloudflareConfig {
        account,
        account_id: None,
        r2: None,
        deployment_id: Some(worker_url.clone()),
        worker_url,
        device_id,
        api_token: Some(api_token),
        worker_api: 0,
        observed: None,
        available: None,
        channel: release::default_channel(),
    })
}

async fn resolve(host: &impl Host, c: &CloudflareConfig) -> Result<String, HostError> {
    let response = send(host, c, "/sync/devices", None).await?;
    match response.status {
        200 => {}
        401 => return Err(unauthorized()),
        403 => return Err(HostError::new("permission", "Worker access denied.")),
        _ => return Err(HostError::new("network", "Could not retrieve devices.")),
    }
    let rows: Value = serde_json::from_str(&response.body).map_err(|_| invalid_device())?;
    let mut active = rows["devices"]
        .as_array()
        .ok_or_else(invalid_device)?
        .iter()
        .filter(|row| row["current"] == true && row["revoked_at_ms"].is_null());
    let row = active.next().ok_or_else(invalid_device)?;
    if active.next().is_some() {
        return Err(invalid_device());
    }
    row["device_id"]
        .as_str()
        .filter(|id| devices::valid_device_id(id))
        .map(str::to_owned)
        .ok_or_else(invalid_device)
}

fn upgrade() -> HostError {
    HostError::new(
        "worker_upgrade",
        "Update Nacho Cloud to enable account sync.",
    )
}

pub(crate) async fn adopt_device(host: &impl Host, input: Value) -> Result<Value, HostError> {
    let mut config = credentials(input)?;
    if config.device_id.is_none() {
        config.device_id = Some(resolve(host, &config).await?);
    }
    let obs = discovery::authenticated_health(host, &config)
        .await
        .map_err(|err| match err.code.as_str() {
            "auth" => unauthorized(),
            "foreign_worker" => upgrade(),
            _ => err,
        })?;
    if !obs.compatible() || !obs.capabilities.iter().any(|cap| cap == "account_sync_v1") {
        return Err(upgrade());
    }
    config.observe(obs);
    api::finish_sign_in(host, config.clone()).await?;
    api::set_default(host, RUNTIME_ID).await?;
    let mut result =
        json!({"ok":true,"worker_url":config.worker_url,"device_id":config.device_id,"sync":null});
    match profile_sync::run(host, &config).await {
        Ok(sync) => result["sync"] = sync,
        Err(err) if err.code == "device_unauthorized" => {
            let _ = api::sign_out(host).await;
            return Err(err);
        }
        Err(err) => result["sync_error"] = json!(err.code),
    }
    Ok(result)
}

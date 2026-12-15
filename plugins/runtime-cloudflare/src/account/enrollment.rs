use super::*;
use crate::release;
use sha2::{Digest, Sha256};

const BOOTSTRAP: &str = "NACHO_BOOTSTRAP_TOKEN";

async fn bootstrap(host: &impl Host, c: &CloudflareConfig, name: &str) -> Result<Value, HostError> {
    let token = provision::generate_token()?;
    let id = account_id(c)?;
    let result = async {
        cli::run(host, id, Command::Secret(BOOTSTRAP, &token)).await?;
        request(
            host,
            c,
            "/sync/enroll",
            Some(json!({"device_name":name,"bootstrap_token":token})),
        )
        .await
    }
    .await;
    cli::run(host, id, Command::DeleteBootstrap)
        .await
        .map_err(|_| {
            HostError::new(
                "cleanup",
                "Could not remove NACHO_BOOTSTRAP_TOKEN. Remove it in Worker settings.",
            )
        })?;
    result
}

async fn enroll(host: &impl Host, c: &CloudflareConfig, input: &Value) -> Result<Value, HostError> {
    let name = input["device_name"].as_str().unwrap_or("Desktop");
    let body = if let Some(code) = input["pair_code"].as_str() {
        json!({"device_name":name,"pair_code":code})
    } else if c.r2 == Some(false) {
        return bootstrap(host, c, name).await;
    } else {
        let id = provision::generate_token()?;
        let nonce = provision::generate_token()?;
        let proof = json!({"nonce_sha256":format!("{:x}",Sha256::digest(nonce.as_bytes())),
            "expires_at_ms":release::now_ms()+300_000})
        .to_string();
        cli::run(host, account_id(c)?, Command::Challenge(&id, &proof)).await?;
        json!({"device_name":name,"challenge_id":id,"nonce":nonce})
    };
    request(host, c, "/sync/enroll", Some(body)).await
}

fn paired(input: &Value) -> Result<CloudflareConfig, HostError> {
    let url = input["worker_url"]
        .as_str()
        .ok_or_else(invalid)?
        .trim_end_matches('/');
    let domain = url
        .strip_prefix("https://")
        .filter(|host| {
            !host.is_empty()
                && host
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
        })
        .ok_or_else(invalid)?;
    let id = input["account_id"].as_str();
    let deployment = input["deployment_id"].as_str().or(id);
    Ok(CloudflareConfig {
        worker_url: url.to_owned(),
        account: input["account"].as_str().unwrap_or(domain).into(),
        account_id: id.map(str::to_owned),
        deployment_id: deployment.map(str::to_owned),
        api_token: None,
        device_id: None,
        r2: None,
        observed: None,
        available: None,
        channel: release::default_channel(),
        worker_api: provision::REQUIRED_WORKER_API,
    })
}

async fn prepare(
    host: &impl Host,
    input: &Value,
    new: bool,
) -> Result<CloudflareConfig, HostError> {
    if !new && input["pair_code"].is_string() {
        return paired(input);
    }
    let c = discovery::discover(host, input, true).await?.config;
    if new != (c.worker_api == 0) {
        return Err(discovery::unchanged(
            "cloudflare_account",
            "Worker status changed. Check the account again.",
        ));
    }
    if !new {
        return Ok(c);
    }
    provision::deploy_new(host, c).await
}

pub(crate) async fn connect(
    host: &impl Host,
    input: &Value,
    new: bool,
) -> Result<Value, HostError> {
    let mut config = prepare(host, input, new).await?;
    let mut result = finish(host, &mut config, input).await?;
    api::set_default(host, RUNTIME_ID).await?;
    result["ok"] = json!(true);
    Ok(result)
}

async fn finish(
    host: &impl Host,
    c: &mut CloudflareConfig,
    input: &Value,
) -> Result<Value, HostError> {
    let enrolled = enroll(host, c, input).await?;
    let token = enrolled["device_token"]
        .as_str()
        .filter(|s| s.starts_with("ndev_"))
        .ok_or_else(invalid)?;
    let id = enrolled["device_id"]
        .as_str()
        .filter(|s| s.starts_with("dev_"))
        .ok_or_else(invalid)?;
    c.api_token = Some(token.into());
    c.device_id = Some(id.into());
    if c.deployment_id.is_none() {
        c.deployment_id = Some(format!("paired-{id}"));
    }
    provision::verify_enrollment(host, c).await?;
    if !discovery::sync_capable(c) {
        return Err(release::unavailable());
    }
    api::finish_sign_in(host, c.clone()).await?;
    let synced = profile_sync::run(host, c).await?;
    Ok(
        json!({"account":c.account,"account_id":c.account_id,"worker_url":c.worker_url,
        "deployment_id":c.deployment_id,"device_id":id,"summary":enrolled["summary"],"sync":synced}),
    )
}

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

pub(super) struct Challenge {
    pub id: String,
    pub nonce: String,
    pub expires_at_ms: i64,
}

impl Challenge {
    pub fn new() -> Result<Self, HostError> {
        Ok(Self {
            id: provision::generate_token()?,
            nonce: provision::generate_token()?,
            expires_at_ms: release::now_ms() + 300_000,
        })
    }

    pub(super) fn proof_hash(&self) -> String {
        hex_lower(Sha256::digest(self.nonce.as_bytes()))
    }

    pub(super) fn proof_body(&self) -> Value {
        json!({"challenge_id": self.id, "nonce_sha256": self.proof_hash()})
    }

    pub async fn upload(&self, host: &impl Host, c: &CloudflareConfig) -> Result<(), HostError> {
        let proof = json!({
            "nonce_sha256": self.proof_hash(),
            "expires_at_ms": self.expires_at_ms,
        })
        .to_string();
        cli::run(host, account_id(c)?, Command::Challenge(&self.id, &proof)).await?;
        Ok(())
    }
}

async fn enroll(host: &impl Host, c: &CloudflareConfig, input: &Value) -> Result<Value, HostError> {
    let name = input["device_name"].as_str().unwrap_or("Desktop");
    if c.r2 == Some(false) {
        return bootstrap(host, c, name).await;
    }
    let challenge = Challenge::new()?;
    challenge.upload(host, c).await?;
    let body = json!({"device_name":name,"challenge_id":challenge.id,"nonce":challenge.nonce});
    request(host, c, "/sync/enroll", Some(body)).await
}

async fn prepare(
    host: &impl Host,
    input: &Value,
    new: bool,
) -> Result<CloudflareConfig, HostError> {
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

pub(crate) async fn connect_auto(host: &impl Host, input: &Value) -> Result<Value, HostError> {
    let discovered = discovery::discover(host, input, true).await?.config;
    let mut config = if discovered.worker_api == 0 {
        provision::deploy_new(host, discovered).await?
    } else {
        discovered
    };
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

fn hex_lower(bytes: impl AsRef<[u8]>) -> String {
    use std::fmt::Write as _;
    let bytes = bytes.as_ref();
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

use crate::{Client, Credentials, Error, INVALID_RESPONSE, Result, http};
use reqwest::{Method, Url};
use serde::Deserialize;
use serde_json::json;

#[cfg(test)]
#[path = "tests/pairing.rs"]
mod tests;

const INVALID_PAIR: Error = Error::Message("Invalid pairing code. Generate a new code on desktop.");

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Code {
    origin: String,
    challenge_id: String,
    nonce: String,
}

impl Code {
    fn parse(raw: &str) -> Result<(Url, Self)> {
        if raw.len() > 8192 {
            return Err(INVALID_PAIR);
        }
        let code: Self = serde_json::from_str(raw).map_err(|_| INVALID_PAIR)?;
        if !(16..=128).contains(&code.challenge_id.len())
            || !code
                .challenge_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            || !(1..=512).contains(&code.nonce.len())
            || !code.nonce.bytes().all(|b| b.is_ascii_graphic())
        {
            return Err(INVALID_PAIR);
        }
        Ok((http::origin(&code.origin)?, code))
    }
}

#[derive(Deserialize)]
struct Enrollment {
    device_id: String,
    device_token: String,
}

#[derive(Deserialize)]
pub struct Health {
    pub ok: bool,
    pub worker_api: u32,
    pub capabilities: Vec<String>,
    pub version: Option<String>,
    pub release: Option<Release>,
}

#[derive(Deserialize)]
pub struct Release {
    pub sequence: u64,
    pub git_sha: String,
    pub build_id: String,
    pub tag: String,
    pub min_api: u32,
    pub max_api: u32,
}

impl Client {
    pub async fn health(&self) -> Result<Health> {
        http::json(
            self.endpoint(Method::GET, "/health"),
            http::Operation::Pairing,
        )
        .await
    }

    pub fn pairing_origin(code: &str) -> Result<String> {
        let (url, _) = Code::parse(code)?;
        Ok(url.origin().ascii_serialization())
    }

    pub async fn pair(code: &str) -> Result<Credentials> {
        let (url, code) = Code::parse(code)?;
        enroll(url, code).await
    }
}

async fn enroll(origin: Url, code: Code) -> Result<Credentials> {
    let mut url = origin.clone();
    url.set_path("/sync/enroll");
    let request = http::transport(None)?.post(url).json(&json!({
        "device_name": "Nacho Android",
        "challenge_id": code.challenge_id,
        "nonce": code.nonce,
    }));
    let result: Enrollment = http::json(request, http::Operation::Pairing).await?;
    if !result.device_id.starts_with("dev_") {
        return Err(INVALID_RESPONSE);
    }
    let token = result.device_token;
    let client = Client {
        origin,
        http: http::transport(Some(&token))?,
        cooldown: http::Cooldown::default(),
    };
    let health = client.health().await?;
    if !health.ok
        || health.worker_api < 6
        || !health.capabilities.iter().any(|c| c == "account_sync_v1")
    {
        return Err(Error::Message(
            "Update Nacho Cloud on desktop and generate a new pairing code.",
        ));
    }
    Ok(Credentials {
        device_id: Some(result.device_id),
        origin: client.origin.origin().ascii_serialization(),
        token,
    })
}

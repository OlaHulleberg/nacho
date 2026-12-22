use nacho_contracts::services;
use nacho_kernel::{Kernel, Payload};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};

pub const MAX_BYTES: usize = 1_048_576;

pub fn valid_session(session: &str) -> bool {
    (1..=160).contains(&session.len())
        && session
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_:".contains(&b))
}

pub fn binding(session: &str, id: &str) -> Option<String> {
    let suffix = id.strip_prefix("listener-")?;
    if !valid_session(session)
        || suffix.len() != 32
        || !suffix.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return None;
    }
    let digest = Sha256::digest(format!("{session}/{id}"));
    let key = u128::from_be_bytes(digest[..16].try_into().ok()?);
    Some(format!("NACHO_HOOK_{key:032X}"))
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Request {
    pub session: String,
    pub id: String,
    pub event: String,
    pub delivery: String,
    pub signature: String,
    pub body: String,
}

pub async fn receive(
    kernel: &Kernel,
    session: &str,
    id: &str,
    header: impl Fn(&str) -> Option<String>,
    bytes: Vec<u8>,
) -> u16 {
    if binding(session, id).is_none() {
        return 404;
    }
    if bytes.len() > MAX_BYTES {
        return 413;
    }
    let Ok(body) = String::from_utf8(bytes) else {
        return 400;
    };
    let request = Request {
        session: session.to_owned(),
        id: id.to_owned(),
        signature: header("x-hub-signature-256").unwrap_or_default(),
        delivery: header("x-github-delivery").unwrap_or_default(),
        event: header("x-github-event").unwrap_or_default(),
        body,
    };
    let Ok(input) = Payload::json(&request) else {
        return 400;
    };
    kernel
        .call_service(services::AUTOMATIONS, "receive_webhook", input)
        .await
        .and_then(|response| response.parse_json())
        .unwrap_or(503)
}

pub(crate) async fn authenticated<H: crate::host::Host>(
    host: &H,
    req: &Request,
) -> Result<bool, crate::host::HostError> {
    let Some(binding) = binding(&req.session, &req.id) else {
        return Ok(false);
    };
    if req.body.len() > MAX_BYTES || req.signature.len() != 71 {
        return Ok(false);
    }
    let verification = json!({
        "binding": binding,
        "signature": req.signature,
        "body": req.body,
    });
    let valid = host
        .call(services::GITHUB, "verify_webhook", verification)
        .await?;
    Ok(valid == true)
}

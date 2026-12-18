use std::collections::BTreeMap;

use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::services;
use serde_json::Value;

use super::db::AuthorityError;
use super::host::AuthorityHost;

pub(crate) const APP_ID: &str = "6285716";
pub(crate) const CLIENT_ID: &str = "Iv23ct7kiaXnvL1SKkXh";
const USER_AGENT: &str = "nacho-cloud-github/0.1";
const DEVICE_VERIFY_URI: &str = "https://github.com/login/device";
const MAX_OAUTH_TOKEN_LEN: usize = 4096;

pub(crate) struct FlowStart {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    pub expires_in_secs: u64,
    pub interval_secs: u64,
}

pub(crate) struct TokenGrant {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_in_secs: Option<u64>,
    pub refresh_token_expires_in_secs: Option<u64>,
}

pub(crate) enum PollOutcome {
    Pending,
    Token(TokenGrant),
}

fn sanitize_message(message: &str) -> String {
    let flattened: String = message
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    flattened.trim().chars().take(240).collect()
}

fn oauth_error(code: &'static str, message: &str) -> AuthorityError {
    AuthorityError::new(400, code, sanitize_message(message))
}

fn encode_component(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn form_body(fields: &[(&str, &str)]) -> String {
    fields
        .iter()
        .map(|(key, value)| format!("{}={}", encode_component(key), encode_component(value)))
        .collect::<Vec<_>>()
        .join("&")
}

fn oauth_headers() -> BTreeMap<String, String> {
    let mut headers = BTreeMap::new();
    headers.insert(
        "accept".to_owned(),
        "application/json".to_owned(),
    );
    headers.insert(
        "content-type".to_owned(),
        "application/x-www-form-urlencoded".to_owned(),
    );
    headers.insert("user-agent".to_owned(), USER_AGENT.to_owned());
    headers
}

async fn oauth_post<H: AuthorityHost>(
    host: &H,
    path: &str,
    body: String,
) -> Result<(u16, Value), AuthorityError> {
    let req = HttpRequest {
        method: "POST".to_owned(),
        url: format!("https://github.com{path}"),
        headers: oauth_headers(),
        body: Some(body),
        timeout_ms: Some(15_000),
    };
    let input = serde_json::to_value(&req)
        .map_err(|_| oauth_error("github_oauth_invalid", "Invalid GitHub sign-in request."))?;
    let value = host
        .call(services::HTTP, "request_no_redirect", input)
        .await
        .map_err(|error| {
            AuthorityError::new(
                502,
                "github_oauth_unavailable",
                sanitize_message(&format!(
                    "Could not reach GitHub sign-in: {}",
                    error.message
                )),
            )
        })?;
    let response: HttpResponse = serde_json::from_value(value).map_err(|_| {
        AuthorityError::new(
            502,
            "github_oauth_unavailable",
            "GitHub sign-in returned an invalid response.",
        )
    })?;
    if (300..400).contains(&response.status) {
        return Err(AuthorityError::new(
            502,
            "github_redirect_rejected",
            "GitHub sign-in redirect was rejected.",
        ));
    }
    let parsed = serde_json::from_str::<Value>(&response.body).unwrap_or(Value::Null);
    Ok((response.status, parsed))
}

fn valid_token_value(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_OAUTH_TOKEN_LEN
        && value.chars().all(|ch| !ch.is_control() && !ch.is_whitespace())
}

fn valid_user_code(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 32
        && value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-')
}

fn valid_verify_uri(value: &str) -> bool {
    value == DEVICE_VERIFY_URI
}

fn parse_flow_start(value: &Value) -> Result<FlowStart, AuthorityError> {
    let device_code = value["device_code"]
        .as_str()
        .filter(|item| valid_token_value(item))
        .ok_or_else(|| oauth_error("github_device_start_failed", "GitHub returned an invalid device code."))?;
    let user_code = value["user_code"]
        .as_str()
        .filter(|item| valid_user_code(item))
        .ok_or_else(|| oauth_error("github_device_start_failed", "GitHub returned an invalid sign-in code."))?;
    let verification_uri = value["verification_uri"]
        .as_str()
        .filter(|item| valid_verify_uri(item))
        .ok_or_else(|| oauth_error("github_device_start_failed", "GitHub returned an invalid sign-in page."))?;
    let expires_in_secs = value["expires_in"]
        .as_u64()
        .unwrap_or(900)
        .clamp(60, 3600);
    let interval_secs = value["interval"]
        .as_u64()
        .unwrap_or(5)
        .clamp(1, 60);
    Ok(FlowStart {
        device_code: device_code.to_owned(),
        user_code: user_code.to_owned(),
        verification_uri: verification_uri.to_owned(),
        expires_in_secs,
        interval_secs,
    })
}

pub(crate) async fn start<H: AuthorityHost>(host: &H) -> Result<FlowStart, AuthorityError> {
    let body = form_body(&[("client_id", CLIENT_ID), ("scope", "offline_access")]);
    let (status, value) = oauth_post(host, "/login/device/code", body).await?;
    if status != 200 {
        return Err(oauth_error(
            "github_device_start_failed",
            "GitHub rejected the sign-in request. Check that device flow is enabled for the app.",
        ));
    }
    parse_flow_start(&value)
}

fn parse_grant(value: &Value) -> Option<TokenGrant> {
    let access_token = value["access_token"]
        .as_str()
        .filter(|item| valid_token_value(item))?
        .to_owned();
    let refresh_token = value["refresh_token"]
        .as_str()
        .filter(|item| valid_token_value(item))
        .map(str::to_owned);
    let expires_in_secs = value["expires_in"].as_u64();
    let refresh_token_expires_in_secs = value["refresh_token_expires_in"].as_u64();
    Some(TokenGrant {
        access_token,
        refresh_token,
        expires_in_secs,
        refresh_token_expires_in_secs,
    })
}

fn poll_error(error: &str, description: Option<&str>) -> Result<PollOutcome, AuthorityError> {
    match error {
        "authorization_pending" | "slow_down" => Ok(PollOutcome::Pending),
        "access_denied" => Err(oauth_error(
            "github_auth_denied",
            "GitHub sign-in was cancelled.",
        )),
        "expired_token" => Err(oauth_error(
            "github_device_expired",
            "GitHub sign-in code expired. Start again.",
        )),
        other => {
            let detail = description
                .map(str::to_owned)
                .unwrap_or_else(|| format!("GitHub sign-in failed: {other}."));
            Err(oauth_error("github_device_failed", &detail))
        }
    }
}

pub(crate) async fn poll<H: AuthorityHost>(
    host: &H,
    device_code: &str,
) -> Result<PollOutcome, AuthorityError> {
    let body = form_body(&[
        ("client_id", CLIENT_ID),
        ("device_code", device_code),
        ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
    ]);
    let (status, value) = oauth_post(host, "/login/oauth/access_token", body).await?;
    if let Some(error) = value["error"].as_str() {
        return poll_error(error, value["error_description"].as_str());
    }
    if status != 200 {
        return Err(oauth_error(
            "github_device_failed",
            "GitHub sign-in could not be completed.",
        ));
    }
    parse_grant(&value)
        .map(PollOutcome::Token)
        .ok_or_else(|| oauth_error("github_device_failed", "GitHub did not return a valid token."))
}

pub(crate) async fn refresh<H: AuthorityHost>(
    host: &H,
    refresh_token: &str,
) -> Result<TokenGrant, AuthorityError> {
    let body = form_body(&[
        ("client_id", CLIENT_ID),
        ("refresh_token", refresh_token),
        ("grant_type", "refresh_token"),
    ]);
    let (status, value) = oauth_post(host, "/login/oauth/access_token", body).await?;
    if let Some(error) = value["error"].as_str() {
        let detail = if error == "bad_refresh_token" {
            "GitHub authorization expired. Connect GitHub again in Settings.".to_owned()
        } else {
            format!("Could not refresh GitHub authorization: {error}.")
        };
        return Err(AuthorityError::new(401, "github_auth_expired", detail));
    }
    if status != 200 {
        return Err(AuthorityError::new(
            401,
            "github_auth_expired",
            "GitHub authorization expired. Connect GitHub again in Settings.",
        ));
    }
    parse_grant(&value).ok_or_else(|| {
        AuthorityError::new(
            401,
            "github_auth_expired",
            "GitHub authorization expired. Connect GitHub again in Settings.",
        )
    })
}

pub(crate) fn login_from_user(value: &Value) -> Option<String> {
    value["login"]
        .as_str()
        .map(str::trim)
        .filter(|login| {
            !login.is_empty()
                && login.len() <= 128
                && login
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
        })
        .map(str::to_owned)
}

pub(crate) fn installation_count(value: &Value) -> Option<u64> {
    if let Some(total) = value["total_count"].as_u64() {
        return Some(total);
    }
    value["installations"].as_array().map(|items| items.len() as u64)
}

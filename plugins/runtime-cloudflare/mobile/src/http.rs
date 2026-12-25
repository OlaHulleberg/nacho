use crate::{Client, Error, INVALID_RESPONSE, Result};
use reqwest::{
    Method, RequestBuilder, Response, Url,
    header::{AUTHORIZATION, HeaderMap, HeaderValue},
    redirect, retry,
};
use serde::de::DeserializeOwned;
use std::time::Duration;

const INVALID_ORIGIN: Error =
    Error::Message("Use a secure Nacho Cloud origin without a path or credentials.");
const INVALID_TOKEN: Error = Error::Message("Invalid device token. Pair this device again.");

pub(super) fn origin(raw: &str) -> Result<Url> {
    let authority = raw.strip_prefix("https://").ok_or(INVALID_ORIGIN)?;
    let authority = authority.strip_suffix('/').unwrap_or(authority);
    if authority.is_empty()
        || authority.contains(['/', '\\', '@', '?', '#', '%'])
        || authority.ends_with(':')
        || authority
            .chars()
            .any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(INVALID_ORIGIN);
    }
    let url = Url::parse(raw).map_err(|_| INVALID_ORIGIN)?;
    let host = url.domain().ok_or(INVALID_ORIGIN)?;
    if !host.contains('.')
        || host.ends_with(".internal")
        || host.ends_with(".localhost")
        || host.len() > 253
        || host.split('.').any(|label| !valid_label(label))
        || url.port() == Some(0)
    {
        return Err(INVALID_ORIGIN);
    }
    Ok(url)
}

fn valid_label(label: &str) -> bool {
    (1..=63).contains(&label.len())
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn authorization(token: &str) -> Result<HeaderValue> {
    if !token
        .strip_prefix("ndev_")
        .is_some_and(|value| value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Err(INVALID_TOKEN);
    }
    let mut value = HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| INVALID_TOKEN)?;
    value.set_sensitive(true);
    Ok(value)
}

pub(super) fn transport(token: Option<&str>) -> Result<reqwest::Client> {
    let mut headers = HeaderMap::new();
    if let Some(token) = token {
        headers.insert(AUTHORIZATION, authorization(token)?);
    }
    reqwest::Client::builder()
        .use_rustls_tls()
        .default_headers(headers)
        .redirect(redirect::Policy::none())
        .retry(retry::never())
        .no_proxy()
        .connect_timeout(Duration::from_secs(15))
        .build()
        .map_err(|_| Error::Message("Could not initialize a secure connection."))
}

impl Client {
    pub(super) fn endpoint(&self, method: Method, path: &str) -> RequestBuilder {
        let mut url = self.origin.clone();
        url.set_path(path);
        self.http.request(method, url)
    }
}

fn network(err: reqwest::Error) -> Error {
    if err.is_timeout() {
        Error::Message("Nacho Cloud timed out. Refresh to check the latest thread state.")
    } else {
        Error::Message("Lost connection to Nacho Cloud. Refresh to check the latest thread state.")
    }
}

pub(super) enum Operation {
    Pairing,
    Refresh,
    Action,
}

async fn response(request: RequestBuilder, operation: Operation) -> Result<Response> {
    let seconds = match operation {
        Operation::Action => 3_600,
        _ => 60,
    };
    let response = request
        .timeout(Duration::from_secs(seconds))
        .send()
        .await
        .map_err(network)?;
    match response.status().as_u16() {
        200..=299 => Ok(response),
        300..=399 => Err(Error::Message("Nacho Cloud redirects are not allowed.")),
        401 if !matches!(operation, Operation::Pairing) => Err(Error::DeviceUnauthorized),
        403 if !matches!(operation, Operation::Pairing) => {
            Err(Error::Message("Access denied by Nacho Cloud."))
        }
        401 | 403 => Err(Error::Message(
            "Access denied. Pair again with a fresh desktop code.",
        )),
        404 => Err(Error::Message(
            "Update Nacho Cloud on desktop to enable this device UI.",
        )),
        409 => Err(Error::Message(
            "Thread is busy. Refresh before sending another turn.",
        )),
        413 => Err(Error::Message(
            "Request too large. Try sending a smaller attachment.",
        )),
        429 => Err(Error::Message("Cloud rate limit reached. Try again later.")),
        _ => Err(Error::Message(
            "Nacho Cloud could not complete the request.",
        )),
    }
}

pub(super) async fn json<T: DeserializeOwned>(
    request: RequestBuilder,
    operation: Operation,
) -> Result<T> {
    let mut response = response(request, operation).await?;
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(network)? {
        if data.len() + chunk.len() > 32 * 1024 * 1024 {
            return Err(Error::Message("Cloud response is too large."));
        }
        data.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&data).map_err(|_| INVALID_RESPONSE)
}

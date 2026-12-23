use crate::{Client, Error, INVALID_RESPONSE, Result};
use reqwest::{
    Method, RequestBuilder, Response, Url,
    header::{AUTHORIZATION, HeaderMap, HeaderValue},
    redirect, retry,
};
use serde::{Serialize, de::DeserializeOwned};
use std::time::Duration;

const INVALID_ORIGIN: Error =
    Error("Use a secure Nacho Cloud origin without a path or credentials.");
const INVALID_TOKEN: Error = Error("Invalid device token. Pair this device again.");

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

pub(super) fn valid_thread(id: &str) -> bool {
    (1..=256).contains(&id.len())
        && !matches!(id, "." | ".." | "account-v1" | "ui" | "sandbox-pool")
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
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
        .read_timeout(Duration::from_secs(60))
        .build()
        .map_err(|_| Error("Could not initialize a secure connection."))
}

impl Client {
    pub(super) fn endpoint(&self, method: Method, path: &str) -> RequestBuilder {
        let mut url = self.origin.clone();
        url.set_path(path);
        self.http.request(method, url)
    }

    pub(super) fn session(
        &self,
        method: Method,
        id: &str,
        action: &[&str],
    ) -> Result<RequestBuilder> {
        if !valid_thread(id) {
            return Err(Error("Invalid thread ID."));
        }
        let mut url = self.origin.clone();
        url.path_segments_mut()
            .map_err(|_| INVALID_ORIGIN)?
            .push("sessions")
            .push(id)
            .extend(action);
        Ok(self.http.request(method, url))
    }

    pub(super) async fn service<T: DeserializeOwned>(
        &self,
        id: &str,
        service: &str,
        method: &str,
        input: &impl Serialize,
    ) -> Result<T> {
        let request = self.session(Method::POST, id, &["service", service, method])?;
        json(request.json(input)).await
    }
}

pub(super) fn network(err: reqwest::Error) -> Error {
    if err.is_timeout() {
        Error("Nacho Cloud timed out. Refresh to check the latest thread state.")
    } else {
        Error("Lost connection to Nacho Cloud. Refresh to check the latest thread state.")
    }
}

pub(super) async fn response(request: RequestBuilder) -> Result<Response> {
    let response = request.send().await.map_err(network)?;
    match response.status().as_u16() {
        200..=299 => Ok(response),
        300..=399 => Err(Error("Nacho Cloud redirects are not allowed.")),
        401 | 403 => Err(Error(
            "Access denied. Pair again with a fresh desktop code.",
        )),
        404 => Err(Error("Cloud resource not found.")),
        409 => Err(Error(
            "Thread is busy. Refresh before sending another turn.",
        )),
        413 => Err(Error(
            "Request too large. Try sending a smaller attachment.",
        )),
        429 => Err(Error("Cloud rate limit reached. Try again later.")),
        _ => Err(Error("Nacho Cloud could not complete the request.")),
    }
}

pub(super) async fn json<T: DeserializeOwned>(request: RequestBuilder) -> Result<T> {
    json_with_timeout(request, Duration::from_secs(60)).await
}

pub(super) async fn json_with_timeout<T: DeserializeOwned>(
    request: RequestBuilder,
    timeout: Duration,
) -> Result<T> {
    let mut response = response(request.timeout(timeout)).await?;
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(network)? {
        if data.len() + chunk.len() > 32 * 1024 * 1024 {
            return Err(Error("Cloud response is too large."));
        }
        data.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&data).map_err(|_| INVALID_RESPONSE)
}

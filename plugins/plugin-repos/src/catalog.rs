use std::collections::BTreeMap;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::services;

use crate::crypto;
use crate::host::{Host, HostError, call_json};
use crate::model::SignedRepoIndex;

const USER_AGENT: &str = "nacho-plugin-repos/0.1.0";

pub(crate) fn index_url(repo_url: &str) -> String {
    format!("{}/index.json", repo_url.trim_end_matches('/'))
}

#[cfg(any(feature = "native", test))]
pub(crate) async fn read_official_index<H: Host>(host: &H) -> Result<serde_json::Value, HostError> {
    use crate::manifest::{OFFICIAL_PUBLIC_KEY, OFFICIAL_REPO_URL};

    let url = index_url(OFFICIAL_REPO_URL);
    let response = send_get_conditional(host, &url, Some("application/json"), None, None).await?;
    let (index, _, _) = verify_response(&url, response, Some(OFFICIAL_PUBLIC_KEY), None)?;
    crate::host::encode(&index)
}

pub(crate) fn verify_response(
    index_url: &str,
    resp: HttpResponse,
    pinned_key: Option<&str>,
    expected_fp: Option<&str>,
) -> Result<(SignedRepoIndex, String, String), HostError> {
    if !(200..300).contains(&resp.status) {
        return Err(HostError::new(
            "http_status",
            format!("HTTP {} fetching {index_url}", resp.status),
        ));
    }
    let binary = resp
        .headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case("content-type"))
        .map(|(_, value)| value.to_ascii_lowercase())
        .is_some_and(|ct| ct.contains("wasm") || ct.contains("octet-stream"));
    let body = if binary {
        STANDARD
            .decode(resp.body)
            .map_err(|_| HostError::new("invalid_index", "invalid base64 index.json"))?
    } else {
        resp.body.into_bytes()
    };
    let index: SignedRepoIndex = serde_json::from_slice(&body)
        .map_err(|err| HostError::new("invalid_index", format!("invalid index.json: {err}")))?;
    let (pub_hex, fp) = crypto::verify_index(&index, pinned_key, expected_fp)?;
    Ok((index, pub_hex, fp))
}

pub(crate) fn header_value(headers: &BTreeMap<String, String>, name: &str) -> Option<String> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

pub(crate) fn build_get_request(
    url: &str,
    accept: Option<&str>,
    auth_header: Option<&str>,
    if_none_match: Option<&str>,
) -> HttpRequest {
    let mut headers = BTreeMap::new();
    headers.insert("user-agent".to_owned(), USER_AGENT.to_owned());
    if let Some(acc) = accept.filter(|s| !s.trim().is_empty()) {
        headers.insert("accept".to_owned(), acc.to_owned());
    }
    if let Some(auth) = auth_header {
        headers.insert("authorization".to_owned(), auth.to_owned());
    }
    if let Some(etag) = if_none_match.map(str::trim).filter(|s| !s.is_empty()) {
        headers.insert("if-none-match".to_owned(), etag.to_owned());
    }
    HttpRequest {
        method: "GET".to_owned(),
        url: url.to_owned(),
        headers,
        body: None,
        timeout_ms: None,
    }
}

pub(crate) async fn send_get_conditional<H: Host>(
    host: &H,
    url: &str,
    accept: Option<&str>,
    auth_header: Option<&str>,
    if_none_match: Option<&str>,
) -> Result<HttpResponse, HostError> {
    let req = build_get_request(url, accept, auth_header, if_none_match);
    call_json(host, services::HTTP, "request", &req).await
}

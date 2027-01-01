use std::collections::BTreeMap;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::services;

use crate::crypto;
use crate::host::{Host, HostError, call_json};
use crate::model::{RepoMeta, RepoPluginEntry, SignedRepoIndex};
use crate::repo_url;

const USER_AGENT: &str = "nacho-plugin-repos/0.1.0";
const UNKNOWN_VERSION: &str = "0.0.0";

pub(crate) fn index_url(repo_url: &str) -> String {
    format!("{}/index.json", repo_url.trim_end_matches('/'))
}

pub(crate) fn synthesize_wasm_index(url: &str) -> SignedRepoIndex {
    let path = url.split('?').next().unwrap_or(url);
    let file = path.rsplit('/').next().unwrap_or(path);
    let stem = file.rsplit_once('.').map_or(file, |(stem, _)| stem);
    let id = if stem.is_empty() { "plugin" } else { stem };
    let name = id.replace(['_', '-'], " ");
    let description = "Plugin installed directly from a .wasm URL.".to_owned();
    SignedRepoIndex {
        format_version: 1,
        repo: RepoMeta {
            name: name.clone(),
            owner: String::new(),
            description: description.clone(),
            url: url.to_owned(),
            public_key: String::new(),
            auth: None,
        },
        generated_at: String::new(),
        plugins: vec![RepoPluginEntry {
            id: id.to_owned(),
            name,
            version: release_tag_version(path).unwrap_or(UNKNOWN_VERSION).to_owned(),
            summary: description,
            category: String::new(),
            provides: Vec::new(),
            requires: Vec::new(),
            min_contracts_version: String::new(),
            wasm_url: url.to_owned(),
            auth_wasm_url: None,
            auth_accept: None,
            sha256: String::new(),
            size_bytes: 0,
            source_url: repo_url::github_project_url(url).unwrap_or_default(),
            icon: None,
        }],
        signature: String::new(),
    }
}

fn release_tag_version(path: &str) -> Option<&str> {
    let (_, tail) = path.split_once("/releases/download/")?;
    let version = tail.split('/').next()?.trim_start_matches('v');
    let numeric = version.starts_with(|ch: char| ch.is_ascii_digit());
    (numeric && version.contains('.')).then_some(version)
}

#[cfg(feature = "native")]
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

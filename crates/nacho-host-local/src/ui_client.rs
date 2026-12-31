use axum::http::HeaderMap;
use nacho_contracts::ui::{UiClientContext, UiClientRequest, UiUpdateReq};
#[cfg(feature = "desktop")]
use reqwest::RequestBuilder;

const HEADER: &str = "x-nacho-ui-client";
const MAX_BYTES: usize = 512;

pub(crate) fn update_request(since_version: Option<u64>) -> UiUpdateReq {
    UiUpdateReq {
        since_version,
        include_surfaces: Some(false),
        bypass_cache: false,
    }
}

fn valid(client: &UiClientContext) -> bool {
    (1..=32).contains(&client.os.len())
        && client
            .os
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

pub(crate) fn request<T>(request: T, client: Option<&UiClientContext>) -> UiClientRequest<T> {
    UiClientRequest {
        request,
        client_context: client.filter(|c| valid(c)).cloned(),
    }
}

pub(crate) fn from_headers(headers: &HeaderMap) -> Option<UiClientContext> {
    let mut values = headers.get_all(HEADER).iter();
    let raw = values.next()?;
    if raw.len() > MAX_BYTES || values.next().is_some() {
        return None;
    }
    let raw = raw.to_str().ok()?.trim_start();
    if !raw.starts_with('{') {
        return None;
    }
    serde_json::from_str(raw).ok().filter(valid)
}

#[cfg(feature = "desktop")]
pub(crate) fn with_header(
    request: RequestBuilder,
    client: Option<&UiClientContext>,
) -> Result<RequestBuilder, serde_json::Error> {
    if let Some(client) = client.filter(|c| valid(c)) {
        let raw = serde_json::to_string(client)?;
        if raw.len() < MAX_BYTES {
            return Ok(request.header(HEADER, raw));
        }
    }
    Ok(request)
}

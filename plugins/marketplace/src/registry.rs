use std::collections::BTreeMap;

use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::marketplace::{PluginPackage, RegistryIndex};
use nacho_contracts::services;

use crate::checksum::{decode_base64, verify_sha256};
use crate::host::{Host, HostError, call_json};

pub(crate) async fn request<H: Host>(
    host: &H,
    method: &str,
    url: &str,
    headers: BTreeMap<String, String>,
    body: Option<String>,
) -> Result<HttpResponse, HostError> {
    let request = HttpRequest {
        method: method.to_owned(),
        url: url.to_owned(),
        headers,
        body,
    };
    call_json(host, services::HTTP, "request", &request).await
}

pub(crate) async fn get_text<H: Host>(host: &H, url: &str) -> Result<String, HostError> {
    let response = request(host, "GET", url, BTreeMap::new(), None).await?;
    if response.status >= 400 {
        return Err(HostError::new(
            "http_status",
            format!("GET {url} returned status {}", response.status),
        ));
    }
    Ok(response.body)
}

pub(crate) async fn fetch_index<H: Host>(
    host: &H,
    registry_url: &str,
) -> Result<RegistryIndex, HostError> {
    let body = get_text(host, registry_url).await?;
    serde_json::from_str(&body)
        .map_err(|error| HostError::new("registry_decode", error.to_string()))
}

pub(crate) async fn find_package<H: Host>(
    host: &H,
    registry_url: &str,
    id: &str,
) -> Result<PluginPackage, HostError> {
    let index = fetch_index(host, registry_url).await?;
    index
        .packages
        .into_iter()
        .find(|package| package.id == id)
        .ok_or_else(|| {
            HostError::new(
                "package_not_found",
                format!("package {id} not found in {registry_url}"),
            )
        })
}

pub(crate) async fn download_verified<H: Host>(
    host: &H,
    package: &PluginPackage,
) -> Result<Vec<u8>, HostError> {
    let body = get_text(host, &package.download_url).await?;
    let bytes = decode_base64(&body)?;
    if !verify_sha256(&bytes, &package.sha256) {
        return Err(HostError::new(
            "checksum_mismatch",
            format!("sha256 mismatch for {}", package.id),
        ));
    }
    Ok(bytes)
}

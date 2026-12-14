use std::collections::BTreeMap;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use nacho_boat_client::lease::now_epoch_ms;
use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::services;
use semver::Version;
use serde::{Deserialize, Serialize};

use crate::host::{Host, call_json};
use crate::manifest::NAMESPACE;
use crate::provision::{Identity, MIN_PROXY_API, PROXY_RELEASE_BASE};
use crate::store;

const CACHE: &str = "proxy_release_v1";
const TTL_MS: u64 = 900_000;
const MAX_RESPONSE_BYTES: usize = 131_072;
const MAX_MANIFEST_BYTES: usize = 65_536;

#[derive(Deserialize, Serialize)]
pub(crate) struct Artifact {
    filename: String,
    url: String,
    size: u64,
    sha256: String,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Release {
    schema_version: u32,
    tag: String,
    immutable_tag: String,
    pub version: String,
    pub build_id: String,
    git_sha: String,
    proxy_api: u32,
    proxy_api_min: u32,
    artifacts: BTreeMap<String, Artifact>,
}

impl Release {
    fn valid(&self) -> bool {
        self.schema_version == 1
            && self.tag == "acp-proxy-latest"
            && self.immutable_tag != self.tag
            && self
                .immutable_tag
                .starts_with(|c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
            && self
                .immutable_tag
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
            && self.git_sha.len() == 40
            && self.git_sha.bytes().all(|c| c.is_ascii_hexdigit())
            && self.git_sha.get(..12) == Some(&self.build_id)
            && Version::parse(&self.version).is_ok()
            && (1..=MIN_PROXY_API).contains(&self.proxy_api_min)
            && self.proxy_api >= MIN_PROXY_API
            && !self.artifacts.is_empty()
            && self
                .artifacts
                .iter()
                .all(|(arch, item)| self.valid_asset(arch, item))
    }

    fn valid_asset(&self, arch: &str, item: &Artifact) -> bool {
        let base = PROXY_RELEASE_BASE.trim_end_matches("acp-proxy-latest");
        matches!(arch, "x86_64" | "aarch64")
            && item.filename == format!("nacho-acp-proxy-linux-{arch}")
            && item.url == format!("{base}{}/{}", self.immutable_tag, item.filename)
            && item.size > 0
            && item.sha256.len() == 64
            && item.sha256.bytes().all(|c| c.is_ascii_hexdigit())
    }

    pub fn advances(&self, current: &Identity) -> bool {
        if self.proxy_api < current.proxy_api {
            return false;
        }
        match (
            Version::parse(&self.version),
            Version::parse(&current.version),
        ) {
            (Ok(next), Ok(old)) if next != old => next > old,
            _ => self.build_id != current.build_id || self.proxy_api > current.proxy_api,
        }
    }
}

#[derive(Default, Deserialize, Serialize)]
pub(crate) struct Cache {
    checked_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    etag: Option<String>,
    pub release: Option<Release>,
}

enum FetchOutcome {
    NotModified(Option<String>),
    Updated {
        release: Release,
        etag: Option<String>,
    },
}

fn header_value(headers: &BTreeMap<String, String>, name: &str) -> Option<String> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

pub(crate) async fn cached<H: Host>(host: &H) -> Cache {
    let mut cache = store::get::<Cache, _>(host, NAMESPACE, CACHE)
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
    cache.release = cache.release.filter(Release::valid);
    cache
}

pub(crate) async fn latest<H: Host>(host: &H, force: bool) -> Option<Release> {
    let cache = cached(host).await;
    let now = now_epoch_ms();
    if !force
        && cache.release.is_some()
        && cache.checked_ms != 0
        && now
            .checked_sub(cache.checked_ms)
            .is_some_and(|age| age < TTL_MS)
    {
        return cache.release;
    }
    let if_none_match = cache.release.as_ref().and(cache.etag.as_deref());
    let next = match fetch(host, if_none_match).await? {
        FetchOutcome::NotModified(new_etag) => Cache {
            checked_ms: now,
            etag: new_etag.or(cache.etag),
            release: Some(cache.release?),
        },
        FetchOutcome::Updated { release, etag } => Cache {
            checked_ms: now,
            etag,
            release: Some(release),
        },
    };
    let _ = store::put(host, NAMESPACE, CACHE, &next).await;
    next.release
}

async fn fetch<H: Host>(host: &H, if_none_match: Option<&str>) -> Option<FetchOutcome> {
    let mut headers = BTreeMap::from([("cache-control".into(), "no-cache".into())]);
    if let Some(etag) = if_none_match.map(str::trim).filter(|s| !s.is_empty()) {
        headers.insert("if-none-match".into(), etag.to_owned());
    }
    let req = HttpRequest {
        method: "GET".into(),
        url: format!("{PROXY_RELEASE_BASE}/manifest.json"),
        headers,
        body: None,
        timeout_ms: Some(4_000),
    };
    let response: HttpResponse = call_json(host, services::HTTP, "request", &req)
        .await
        .ok()?;
    let etag = header_value(&response.headers, "etag");
    if response.status == 304 && if_none_match.is_some() {
        return Some(FetchOutcome::NotModified(etag));
    }
    let release = parse_manifest(response)?;
    Some(FetchOutcome::Updated { release, etag })
}

pub(crate) fn parse_manifest(response: HttpResponse) -> Option<Release> {
    if response.status != 200 || response.body.len() > MAX_RESPONSE_BYTES {
        return None;
    }
    let binary = response
        .headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case("content-type"))
        .map(|(_, value)| value.to_ascii_lowercase())
        .is_some_and(|ct| ct.contains("wasm") || ct.contains("octet-stream"));
    let body = if binary {
        String::from_utf8(STANDARD.decode(response.body).ok()?).ok()?
    } else {
        response.body
    };
    if body.len() > MAX_MANIFEST_BYTES {
        return None;
    }
    serde_json::from_str(&body).ok().filter(Release::valid)
}

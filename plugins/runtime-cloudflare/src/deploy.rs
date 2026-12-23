use std::collections::BTreeMap;

use base64::{Engine, engine::general_purpose::STANDARD};
use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::protocol::ParallelCall;
use nacho_contracts::services;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::archive;
use crate::cli::{self, Command};
use crate::host::{Host, HostError, call_json, encode, join_all};
use crate::identity;
use crate::manifest::NAMESPACE;
use crate::release::{Release, Target, now_ms};
use crate::store;

const DEFAULT_RELEASE: &str =
    "https://github.com/OlaHulleberg/nacho/releases/download/cf-worker-latest";
const INDEX: &str = "cf-build-output.json";
const VERIFIED_CACHE_KEY: &str = "verified_release_v1";
const POLICY_VERSION: u32 = 1;

#[derive(Deserialize)]
struct Index {
    worker_api: u32,
    release: Release,
    root: String,
    tools: BTreeMap<String, String>,
    variants: BTreeMap<String, Variant>,
}

#[derive(Deserialize)]
struct Variant {
    asset: String,
    files: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct VerifiedReleaseCache {
    base_url: String,
    policy_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    etag: Option<String>,
    sums_sha256: String,
    sums_text: String,
    build_output_json: String,
    target: Target,
    verified_at_ms: i64,
}

fn invalid() -> HostError {
    HostError::new(
        "cloudflare_bundle",
        "Invalid or incompatible Worker release manifest.",
    )
}

fn header_value(headers: &BTreeMap<String, String>, name: &str) -> Option<String> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex_lower(Sha256::digest(bytes))
}

fn build_download_request(base: &str, name: &str, if_none_match: Option<&str>) -> HttpRequest {
    let mut headers = BTreeMap::new();
    if let Some(etag) = if_none_match.map(str::trim).filter(|s| !s.is_empty()) {
        headers.insert("if-none-match".to_owned(), etag.to_owned());
    }
    HttpRequest {
        method: "GET".to_owned(),
        url: format!("{base}/{name}"),
        headers,
        body: None,
        timeout_ms: Some(120_000),
    }
}

fn decode_body(name: &str, response: HttpResponse) -> Result<Vec<u8>, HostError> {
    if response.status != 200 {
        return Err(HostError::new(
            "cloudflare_bundle",
            format!("Worker release unavailable (HTTP {}).", response.status),
        ));
    }
    let binary = response.headers.iter().any(|(key, value)| {
        key.eq_ignore_ascii_case("content-type")
            && value.to_ascii_lowercase().contains("octet-stream")
    });
    if binary || name.ends_with(".tar.gz") {
        STANDARD.decode(response.body).map_err(|_| invalid())
    } else {
        Ok(response.body.into_bytes())
    }
}

async fn download_archive<H: Host>(
    host: &H,
    base: &str,
    name: &str,
) -> Result<(String, Vec<u8>), HostError> {
    let request = build_download_request(base, name, None);
    let response: HttpResponse = call_json(host, services::HTTP, "request", &request)
        .await
        .map_err(|_| HostError::new("cloudflare_bundle", "Worker release download failed."))?;
    if response.status != 200 {
        return Err(HostError::new(
            "cloudflare_bundle",
            format!("Worker release unavailable (HTTP {}).", response.status),
        ));
    }
    let bytes = STANDARD.decode(&response.body).map_err(|_| invalid())?;
    Ok((response.body, bytes))
}

pub(crate) async fn parallel_http_pair<H: Host>(
    host: &H,
    first: HttpRequest,
    second: HttpRequest,
) -> (
    Result<HttpResponse, HostError>,
    Result<HttpResponse, HostError>,
) {
    if let (Ok(in_a), Ok(in_b)) = (encode(&first), encode(&second)) {
        let calls = vec![
            ParallelCall {
                service: services::HTTP.to_owned(),
                method: "request".to_owned(),
                input: in_a,
            },
            ParallelCall {
                service: services::HTTP.to_owned(),
                method: "request".to_owned(),
                input: in_b,
            },
        ];
        if let Ok(results) = call_json::<_, _, Vec<Result<Value, String>>>(
            host,
            services::KERNEL_CONTROL,
            "call_parallel",
            &calls,
        )
        .await
            && results.len() == 2
        {
            let mut iter = results.into_iter();
            return (
                decode_parallel_http(iter.next()),
                decode_parallel_http(iter.next()),
            );
        }
    }
    let mut results = join_all(vec![
        call_json::<_, _, HttpResponse>(host, services::HTTP, "request", &first),
        call_json::<_, _, HttpResponse>(host, services::HTTP, "request", &second),
    ])
    .await
    .into_iter();
    let res_a = results
        .next()
        .unwrap_or_else(|| Err(HostError::new("cloudflare_bundle", "HTTP request missing.")));
    let res_b = results
        .next()
        .unwrap_or_else(|| Err(HostError::new("cloudflare_bundle", "HTTP request missing.")));
    (res_a, res_b)
}

fn decode_parallel_http(slot: Option<Result<Value, String>>) -> Result<HttpResponse, HostError> {
    match slot {
        Some(Ok(value)) => serde_json::from_value(value)
            .map_err(|_| HostError::new("cloudflare_bundle", "Worker release download failed.")),
        Some(Err(message)) => Err(HostError::new("cloudflare_bundle", message)),
        None => Err(HostError::new(
            "cloudflare_bundle",
            "Worker release download failed.",
        )),
    }
}

fn check_asset(sums: &str, name: &str, bytes: &[u8]) -> Result<(), HostError> {
    let mut matches = sums
        .lines()
        .filter_map(|line| line.split_once("  "))
        .filter(|(_, file)| *file == name);
    let (hash, _) = matches.next().ok_or_else(invalid)?;
    if matches.next().is_some() {
        return Err(invalid());
    }
    archive::verify(bytes, hash)
}

fn parse_verified_index(bytes: &[u8]) -> Result<(Target, BTreeMap<String, Variant>), HostError> {
    let index: Index = serde_json::from_slice(bytes).map_err(|_| invalid())?;
    if index.worker_api != index.release.worker_api
        || index.root != ".cloudflare/output/v1"
        || !index
            .tools
            .get("cf")
            .is_some_and(|v| cli::supported_version(v))
    {
        return Err(invalid());
    }
    let target = Target {
        release: index.release,
        manifest_digest: sha256_hex(bytes),
    };
    Ok((target, index.variants))
}

fn verified_from_cache(cached: &VerifiedReleaseCache) -> Option<VerifiedRelease> {
    if sha256_hex(cached.sums_text.as_bytes()) != cached.sums_sha256 {
        return None;
    }
    let index_bytes = cached.build_output_json.as_bytes();
    check_asset(&cached.sums_text, INDEX, index_bytes).ok()?;
    let (target, variants) = parse_verified_index(index_bytes).ok()?;
    if target != cached.target {
        return None;
    }
    Some(VerifiedRelease {
        target,
        base: cached.base_url.clone(),
        sums: cached.sums_text.clone(),
        variants,
    })
}

pub(crate) struct PreparedSums {
    base: String,
    cached: Option<VerifiedReleaseCache>,
    pub(crate) request: HttpRequest,
}

pub(crate) struct VerifiedRelease {
    pub target: Target,
    base: String,
    sums: String,
    variants: BTreeMap<String, Variant>,
}

pub(crate) async fn prepare_sums<H: Host>(host: &H) -> Result<PreparedSums, HostError> {
    let url = identity::env(host, "NACHO_CF_WORKER_BUNDLE_URL").await?;
    let base = url
        .as_deref()
        .unwrap_or(DEFAULT_RELEASE)
        .trim_end_matches('/')
        .to_owned();
    let cached = store::get::<VerifiedReleaseCache, _>(host, NAMESPACE, VERIFIED_CACHE_KEY)
        .await
        .ok()
        .flatten()
        .filter(|entry| {
            entry.base_url == base
                && entry.policy_version == POLICY_VERSION
                && verified_from_cache(entry).is_some()
        });
    let etag = cached.as_ref().and_then(|entry| entry.etag.as_deref());
    let request = build_download_request(&base, "SHA256SUMS", etag);
    Ok(PreparedSums {
        base,
        cached,
        request,
    })
}

pub(crate) async fn finish_verified_release<H: Host>(
    host: &H,
    account: &str,
    prepared: PreparedSums,
    sums_response: HttpResponse,
) -> Result<VerifiedRelease, HostError> {
    let response_etag = header_value(&sums_response.headers, "etag");
    if sums_response.status == 304 {
        return reuse_on_not_modified(host, prepared.cached, response_etag).await;
    }
    let sums_bytes = decode_body("SHA256SUMS", sums_response)?;
    let sums_sha256 = sha256_hex(&sums_bytes);
    if let Some(mut cached) = prepared
        .cached
        .filter(|entry| entry.sums_sha256 == sums_sha256)
        && let Some(reused) = verified_from_cache(&cached)
    {
        if response_etag.is_some() && response_etag != cached.etag {
            cached.etag = response_etag;
            let _ = store::put(host, NAMESPACE, VERIFIED_CACHE_KEY, &cached).await;
        }
        return Ok(reused);
    }
    verify_and_cache(host, account, &prepared.base, sums_bytes, response_etag).await
}

async fn reuse_on_not_modified<H: Host>(
    host: &H,
    cached: Option<VerifiedReleaseCache>,
    response_etag: Option<String>,
) -> Result<VerifiedRelease, HostError> {
    let Some(mut entry) = cached.filter(|c| c.etag.is_some()) else {
        return Err(HostError::new(
            "cloudflare_bundle",
            "Worker release unavailable (HTTP 304).",
        ));
    };
    let reused = verified_from_cache(&entry).ok_or_else(invalid)?;
    if response_etag.is_some() && response_etag != entry.etag {
        entry.etag = response_etag;
        let _ = store::put(host, NAMESPACE, VERIFIED_CACHE_KEY, &entry).await;
    }
    Ok(reused)
}

async fn verify_and_cache<H: Host>(
    host: &H,
    account: &str,
    base: &str,
    sums_bytes: Vec<u8>,
    etag: Option<String>,
) -> Result<VerifiedRelease, HostError> {
    let (bundle_res, index_res) = parallel_http_pair(
        host,
        build_download_request(base, "SHA256SUMS.sigstore.json", None),
        build_download_request(base, INDEX, None),
    )
    .await;
    let bundle_bytes = decode_body("SHA256SUMS.sigstore.json", bundle_res?)?;
    let index_bytes = decode_body(INDEX, index_res?)?;
    cli::run(host, account, Command::Verify(&sums_bytes, &bundle_bytes)).await?;
    let sums_text = std::str::from_utf8(&sums_bytes).map_err(|_| invalid())?;
    check_asset(sums_text, INDEX, &index_bytes)?;
    let (target, variants) = parse_verified_index(&index_bytes)?;
    let build_output_json = std::str::from_utf8(&index_bytes)
        .map_err(|_| invalid())?
        .to_owned();
    let cache_entry = VerifiedReleaseCache {
        base_url: base.to_owned(),
        policy_version: POLICY_VERSION,
        etag,
        sums_sha256: sha256_hex(&sums_bytes),
        sums_text: sums_text.to_owned(),
        build_output_json,
        target: target.clone(),
        verified_at_ms: now_ms(),
    };
    let _ = store::put(host, NAMESPACE, VERIFIED_CACHE_KEY, &cache_entry).await;
    Ok(VerifiedRelease {
        target,
        base: base.to_owned(),
        sums: sums_text.to_owned(),
        variants,
    })
}

pub(crate) async fn verified_release<H: Host>(
    host: &H,
    account: &str,
) -> Result<VerifiedRelease, HostError> {
    let prepared = prepare_sums(host).await?;
    let response: HttpResponse = call_json(host, services::HTTP, "request", &prepared.request)
        .await
        .map_err(|_| HostError::new("cloudflare_bundle", "Worker release download failed."))?;
    finish_verified_release(host, account, prepared, response).await
}

impl VerifiedRelease {
    pub async fn files<H: Host>(&mut self, host: &H, variant: &str) -> Result<String, HostError> {
        let record = self.variants.remove(variant).ok_or_else(invalid)?;
        if record.asset != format!("cf-build-output-{variant}.tar.gz") {
            return Err(invalid());
        }
        let (encoded, archive) = download_archive(host, &self.base, &record.asset).await?;
        check_asset(&self.sums, &record.asset, &archive)?;
        archive::verify_archive(&archive, record.files)?;
        Ok(format!("{}\n{encoded}", encoded.len()))
    }
}

fn hex_lower(bytes: impl AsRef<[u8]>) -> String {
    use std::fmt::Write as _;
    let bytes = bytes.as_ref();
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

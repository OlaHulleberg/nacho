use std::collections::BTreeMap;

use base64::{Engine, engine::general_purpose::STANDARD};
use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::services;
use serde::Deserialize;

use crate::archive;
use crate::cli::{self, Command};
use crate::host::{Host, HostError, call_json};
use crate::identity;
use crate::release::{Release, Target};
use sha2::{Digest, Sha256};

const DEFAULT_RELEASE: &str =
    "https://github.com/OlaHulleberg/nacho/releases/download/cf-worker-latest";
const INDEX: &str = "cf-build-output.json";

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

fn invalid() -> HostError {
    HostError::new(
        "cloudflare_bundle",
        "Invalid or incompatible Worker release manifest.",
    )
}

async fn download<H: Host>(host: &H, base: &str, name: &str) -> Result<Vec<u8>, HostError> {
    let request = HttpRequest {
        method: "GET".to_owned(),
        url: format!("{base}/{name}"),
        timeout_ms: Some(120_000),
        ..Default::default()
    };
    let response: HttpResponse = call_json(host, services::HTTP, "request", &request)
        .await
        .map_err(|_| HostError::new("cloudflare_bundle", "Worker release download failed."))?;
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

pub(crate) struct VerifiedRelease {
    pub target: Target,
    base: String,
    sums: String,
    variants: BTreeMap<String, Variant>,
}

pub(crate) async fn verified_release<H: Host>(
    host: &H,
    account: &str,
) -> Result<VerifiedRelease, HostError> {
    let url = identity::env(host, "NACHO_CF_WORKER_BUNDLE_URL").await?;
    let base = url
        .as_deref()
        .unwrap_or(DEFAULT_RELEASE)
        .trim_end_matches('/');
    let sums = download(host, base, "SHA256SUMS").await?;
    let bundle = download(host, base, "SHA256SUMS.sigstore.json").await?;
    cli::run(host, account, Command::Verify(&sums, &bundle)).await?;
    let sums = std::str::from_utf8(&sums).map_err(|_| invalid())?;
    let bytes = download(host, base, INDEX).await?;
    check_asset(sums, INDEX, &bytes)?;
    let index: Index = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    if index.worker_api != index.release.worker_api
        || index.root != ".cloudflare/output/v1"
        || index.tools.get("cf").map(String::as_str) != Some("1.1.0")
    {
        return Err(invalid());
    }
    Ok(VerifiedRelease {
        target: Target {
            release: index.release,
            manifest_digest: format!("{:x}", Sha256::digest(bytes)),
        },
        base: base.to_owned(),
        sums: sums.to_owned(),
        variants: index.variants,
    })
}

impl VerifiedRelease {
    pub async fn files<H: Host>(&mut self, host: &H, variant: &str) -> Result<String, HostError> {
        let record = self.variants.remove(variant).ok_or_else(invalid)?;
        if record.asset != format!("cf-build-output-{variant}.tar.gz") {
            return Err(invalid());
        }
        let archive = download(host, &self.base, &record.asset).await?;
        check_asset(&self.sums, &record.asset, &archive)?;
        archive::files(&archive, record.files)
    }
}

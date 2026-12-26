use nacho_mobile_client::{Client, Health, Release};
use reqwest::Client as Http;
use serde::{Deserialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::{fs::File, io::Write, path::PathBuf, time::Duration};

const PACKAGE: &str = "app.getnacho.android";
const MANIFEST: &str =
    "https://github.com/OlaHulleberg/nacho/releases/download/android-latest/latest.json";
const APK: &str =
    "https://github.com/OlaHulleberg/nacho/releases/download/android-latest/Nacho-arm64.apk";
const BUNDLE: &str =
    "https://github.com/OlaHulleberg/nacho/releases/download/cf-worker-latest/cf-build-output.json";
const LIMIT: u64 = 256 * 1024 * 1024;
type Result<T> = std::result::Result<T, &'static str>;

#[derive(Deserialize)]
pub struct Installed {
    pub package: String,
    pub version_code: u64,
    pub version_name: String,
    pub cache: PathBuf,
}

impl Installed {
    pub fn automatic(&self) -> bool {
        self.package == PACKAGE
    }

    pub fn cleanup(&self) {
        let _ = std::fs::remove_file(self.cache.join("update.apk"));
    }
}

#[derive(Clone, Deserialize)]
pub struct Latest {
    package: String,
    pub version_code: u64,
    pub version_name: String,
    sha256: String,
    size: u64,
    pub git_sha: String,
    apk_url: String,
    pub min_worker_api: u32,
}

impl Latest {
    fn available(&self, local: &Installed) -> Result<bool> {
        if self.package != PACKAGE
            || self.apk_url != APK
            || !(1..=LIMIT).contains(&self.size)
            || self.sha256.len() != 64
            || !self.sha256.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err("Invalid Android release.");
        }
        Ok(self.version_code > local.version_code)
    }
}

#[derive(Deserialize)]
struct Bundle {
    release: Release,
}

pub struct WorkerStatus {
    pub newer: bool,
    pub message: String,
}

fn compare(health: Health, bundle: Bundle) -> Option<WorkerStatus> {
    let current = health.release?.sequence;
    let latest = bundle.release.sequence;
    let newer = latest > current;
    let message = if newer {
        format!(
            "Cloud Worker + plugins #{current} → #{latest} · Auto-deploys when an enrolled desktop with Cloudflare CLI is online."
        )
    } else {
        format!("Cloud Worker + plugins #{current} up to date.")
    };
    health.ok.then_some(WorkerStatus { newer, message })
}

fn public_client() -> Result<Http> {
    Http::builder()
        .use_rustls_tls()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::limited(5))
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|_| "Cannot start update check.")
}

async fn metadata<T: DeserializeOwned>(http: &Http, url: &str) -> Option<T> {
    let mut response = http.get(url).send().await.ok()?.error_for_status().ok()?;
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if data.len() + chunk.len() > 128 * 1024 {
            return None;
        }
        data.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&data).ok()
}

pub async fn worker(client: Client) -> Option<WorkerStatus> {
    let http = public_client().ok()?;
    let (health, bundle) = tokio::join!(client.health(), metadata(&http, BUNDLE));
    compare(health.ok()?, bundle?)
}

async fn manifest(http: &Http, local: &Installed) -> Result<Option<Latest>> {
    let latest: Latest = metadata(http, MANIFEST)
        .await
        .ok_or("Android update check failed.")?;
    Ok(latest.available(local)?.then_some(latest))
}

pub async fn check(local: &Installed) -> Result<Option<Latest>> {
    manifest(&public_client()?, local).await
}

#[derive(Default)]
struct Verification {
    digest: Sha256,
    bytes: u64,
}

impl Verification {
    fn accept(&mut self, chunk: &[u8], release: &Latest) -> bool {
        self.bytes += chunk.len() as u64;
        if self.bytes > release.size || self.bytes > LIMIT {
            return false;
        }
        self.digest.update(chunk);
        true
    }

    fn matches(self, release: &Latest) -> bool {
        use std::fmt::Write as _;
        let mut digest = String::with_capacity(64);
        for byte in self.digest.finalize() {
            let _ = write!(digest, "{byte:02x}");
        }
        self.bytes == release.size && digest.eq_ignore_ascii_case(&release.sha256)
    }
}

async fn stream(
    http: &Http,
    release: &Latest,
    mut file: File,
    progress: &impl Fn(u64),
) -> Result<bool> {
    let failed = "APK download failed.";
    let mut response = http
        .get(APK)
        .timeout(Duration::from_secs(300))
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|_| failed)?;
    let mut verification = Verification::default();
    let mut percent = 0;
    while let Some(chunk) = response.chunk().await.map_err(|_| failed)? {
        if !verification.accept(&chunk, release) {
            return Ok(false);
        }
        file.write_all(&chunk).map_err(|_| "Cannot save APK.")?;
        let next = verification.bytes * 100 / release.size;
        if next != percent {
            percent = next;
            progress(percent);
        }
    }
    Ok(verification.matches(release))
}

async fn retry_mismatch<F: Future<Output = Result<bool>>>(
    mut attempt: impl FnMut(bool) -> F,
) -> Result<()> {
    if attempt(false).await? || attempt(true).await? {
        Ok(())
    } else {
        Err("APK verification failed.")
    }
}

pub async fn download(local: &Installed, release: Latest, progress: impl Fn(u64)) -> Result<()> {
    let http = &public_client()?;
    let progress = &progress;
    let original = &release;
    let result = retry_mismatch(|retry| async move {
        let release = if retry {
            manifest(http, local)
                .await?
                .ok_or("Release changed. Check again.")?
        } else {
            original.clone()
        };
        if !release.available(local)? {
            return Err("Release no longer available.");
        }
        let file = File::create(local.cache.join("update.apk")).map_err(|_| "Cannot save APK.")?;
        stream(http, &release, file, progress).await
    })
    .await;
    if result.is_err() {
        local.cleanup();
    }
    result
}

#[cfg(test)]
mod tests;

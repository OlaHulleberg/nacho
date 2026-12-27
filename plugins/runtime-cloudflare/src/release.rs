use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::services;
use serde::{Deserialize, Serialize};

use crate::api::{CloudflareConfig, auth_headers};
use crate::host::{Host, HostError, call_json};
use crate::provision::REQUIRED_WORKER_API;

pub(crate) fn default_channel() -> String {
    "cf-worker-latest".to_owned()
}

pub(crate) fn now_ms() -> i64 {
    (time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as i64
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Release {
    pub worker_api: u32,
    pub min_api: u32,
    pub max_api: u32,
    pub do_schema: u32,
    pub tag: String,
    pub sequence: u64,
    pub git_sha: String,
    pub build_id: String,
}

impl Release {
    fn valid(&self) -> bool {
        self.worker_api >= REQUIRED_WORKER_API
            && self.min_api > 0
            && self.min_api <= self.worker_api
            && self.worker_api <= self.max_api
            && self.do_schema > 0
            && !self.tag.is_empty()
            && !self.build_id.is_empty()
            && !self.git_sha.is_empty()
    }

    pub fn compatible(&self) -> bool {
        (self.min_api..=self.max_api).contains(&REQUIRED_WORKER_API)
    }

    pub fn supported(&self, channel: &str) -> bool {
        self.valid()
            && self.compatible()
            && self.tag == channel
            && self.sequence > 0
            && self.git_sha.len() == 40
            && self.git_sha.bytes().all(|b| b.is_ascii_hexdigit())
            && self.do_schema == 1
    }

    pub fn newer_than(&self, other: &Self) -> bool {
        self.tag == other.tag
            && self.worker_api >= other.worker_api
            && self.do_schema >= other.do_schema
            && self.sequence > other.sequence
            && self.git_sha != other.git_sha
            && self.build_id != other.build_id
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Target {
    pub release: Release,
    pub manifest_digest: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Observation {
    #[serde(default)]
    pub capabilities: Vec<String>,
    pub worker_api: u32,
    pub release: Option<Release>,
    pub observed_at_ms: i64,
    pub highest_sequence: u64,
    pub manifest_digest: Option<String>,
}

impl Observation {
    pub fn pairing_challenge(&self) -> bool {
        self.compatible()
            && self
                .capabilities
                .iter()
                .any(|cap| cap == "pairing_challenge_v1")
    }

    pub fn followups_push(&self) -> bool {
        self.compatible()
            && self
                .capabilities
                .iter()
                .any(|cap| cap == "followups_push_v1")
    }

    pub fn boat_inventory(&self) -> bool {
        self.compatible()
            && self.capabilities.iter().any(|cap| cap == "pool_revisions_v1")
            && self.capabilities.iter().any(|cap| cap == "boat_inventory_v1")
    }

    pub fn compatible(&self) -> bool {
        self.release
            .as_ref()
            .map_or(self.worker_api >= REQUIRED_WORKER_API, Release::compatible)
    }

    pub fn allows(&self, target: &Target) -> bool {
        target.release.sequence > self.highest_sequence
            && target.release.worker_api >= self.worker_api
            && self.manifest_digest.as_ref() != Some(&target.manifest_digest)
            && self
                .release
                .as_ref()
                .is_none_or(|old| target.release.newer_than(old))
    }
}

impl CloudflareConfig {
    pub fn pairing_challenge(&self) -> bool {
        self.observed
            .as_ref()
            .is_some_and(Observation::pairing_challenge)
    }

    pub fn followups_push(&self) -> bool {
        self.observed
            .as_ref()
            .is_some_and(Observation::followups_push)
    }

    pub fn managed_pool(&self) -> bool {
        self.observed.as_ref().is_some_and(|obs| {
            obs.capabilities
                .iter()
                .any(|cap| cap == "pool_revisions_v1")
        })
    }

    pub fn observe(&mut self, mut current: Observation) {
        if let Some(old) = &self.observed {
            current.highest_sequence = current.highest_sequence.max(old.highest_sequence);
            if old.release == current.release && current.manifest_digest.is_none() {
                current.manifest_digest.clone_from(&old.manifest_digest);
            }
        }
        if self.observed.as_ref().is_none_or(|old| {
            old.release != current.release || old.worker_api != current.worker_api
        }) {
            self.available = None;
        }
        self.worker_api = current.worker_api;
        self.observed = Some(current);
    }
}

#[derive(Deserialize)]
struct Health {
    #[serde(default)]
    capabilities: Vec<String>,
    ok: bool,
    worker_api: u32,
    release: Option<Release>,
}

pub(crate) fn health_request(config: &CloudflareConfig, timeout_ms: u64) -> Option<HttpRequest> {
    if !config.enrolled() {
        return None;
    }
    let mut headers = auth_headers(config);
    headers.insert("cache-control".to_owned(), "no-cache".to_owned());
    Some(HttpRequest {
        method: "GET".to_owned(),
        url: format!("{}/health", config.worker_url.trim_end_matches('/')),
        headers,
        body: None,
        timeout_ms: Some(timeout_ms),
    })
}

pub(crate) fn parse_health(resp: HttpResponse) -> Option<Observation> {
    if resp.status != 200 {
        return None;
    }
    let health: Health = serde_json::from_str(&resp.body).ok()?;
    if !health.ok
        || health.worker_api < REQUIRED_WORKER_API
        || health
            .release
            .as_ref()
            .is_some_and(|r| !r.valid() || r.worker_api != health.worker_api)
    {
        return None;
    }
    Some(Observation {
        capabilities: health.capabilities,
        worker_api: health.worker_api,
        highest_sequence: health.release.as_ref().map_or(0, |r| r.sequence),
        release: health.release,
        observed_at_ms: now_ms(),
        manifest_digest: None,
    })
}

pub(crate) async fn probe<H: Host>(host: &H, config: &CloudflareConfig) -> Option<Observation> {
    let req = health_request(config, 10_000)?;
    let resp: HttpResponse = call_json(host, services::HTTP, "request", &req)
        .await
        .ok()?;
    crate::api::report_http_status(host, config, resp.status).await;
    parse_health(resp)
}

pub(crate) fn unavailable() -> HostError {
    HostError::new(
        "cloudflare_health",
        "Cannot verify the deployed Worker. Check its health and connection before updating.",
    )
}

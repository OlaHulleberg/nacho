use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::services;
use nacho_contracts::storage::{LogAppendReq, LogAppendRes};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::api::CloudflareConfig;
use crate::host::{Host, HostError, call_json, encode};
use crate::manifest::NAMESPACE;
use crate::release::{self, Observation, Target, now_ms};
use crate::store;

pub(crate) const DEPLOY_LEASE_KEY: &str = "worker_deploy_lease";
const CLOUD_UPDATES_CAP: &str = "cloud_updates_v1";
const DEPLOY_LEASE_TIMEOUT_MS: u64 = 6_000;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct DeployLease {
    #[serde(default)]
    pub lease_id: u64,
    #[serde(default)]
    pub device_id: String,
    #[serde(default)]
    pub device_name: String,
    #[serde(default)]
    pub target_build_id: String,
    #[serde(default)]
    pub target_sequence: u64,
    #[serde(default)]
    pub acquired_at_ms: i64,
    #[serde(default)]
    pub expires_at_ms: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RolloutSummary {
    #[serde(default)]
    pub target_build_id: String,
    #[serde(default)]
    pub target_sequence: u64,
    #[serde(default)]
    pub outcome: String,
    #[serde(default)]
    pub device_id: String,
    #[serde(default)]
    pub device_name: String,
    #[serde(default)]
    pub updated_at_ms: i64,
    #[serde(default)]
    pub message: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PendingDeployLease {
    #[serde(default)]
    pub device_id: String,
    #[serde(default)]
    pub device_name: String,
    #[serde(default)]
    pub target_build_id: String,
    #[serde(default)]
    pub target_sequence: u64,
    #[serde(default)]
    pub requested_at_ms: i64,
    #[serde(default)]
    pub expires_at_ms: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct DeployLeaseState {
    #[serde(default)]
    pub active_pause_phase: Option<String>,
    #[serde(default)]
    pub progress: Option<String>,
    #[serde(default)]
    pub conflicting_turns: Option<u64>,
    #[serde(default)]
    pub active: Option<DeployLease>,
    #[serde(default)]
    pub pending: Option<PendingDeployLease>,
    #[serde(default)]
    pub last_rollout: Option<RolloutSummary>,
    #[serde(default)]
    pub highest_sequence: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AcquireOutcome {
    Acquired(u64),
    AlreadyCurrent,
    Held(String),
    Busy(String),
    Cancelled(String),
}

pub(crate) fn cloud_updates(config: &CloudflareConfig) -> bool {
    config
        .observed
        .as_ref()
        .is_some_and(|obs| obs.capabilities.iter().any(|cap| cap == CLOUD_UPDATES_CAP))
}

fn lease_url(config: &CloudflareConfig) -> String {
    format!(
        "{}/pool/deploy-lease",
        config.worker_url.trim_end_matches('/')
    )
}

fn active_lease(state: &DeployLeaseState, now: i64) -> Option<&DeployLease> {
    state
        .active
        .as_ref()
        .filter(|lease| lease.expires_at_ms > now)
}

fn lease_message(lease: &DeployLease) -> String {
    let trimmed = lease.device_name.trim();
    let device = if trimmed.is_empty() {
        "another device"
    } else {
        trimmed
    };
    format!("Updating via {device}…")
}

pub(crate) fn active_lease_message(state: &DeployLeaseState, now: i64) -> Option<String> {
    active_lease(state, now).map(lease_message)
}

pub(crate) fn pending_lease_message(state: &DeployLeaseState, now: i64) -> Option<String> {
    state
        .pending
        .as_ref()
        .filter(|pending| pending.expires_at_ms > now)
        .map(|_| "Update deferred while threads are busy.".to_owned())
}

pub(crate) async fn cached_deploy_lease<H: Host>(host: &H) -> Option<DeployLeaseState> {
    store::get::<DeployLeaseState, _>(host, NAMESPACE, DEPLOY_LEASE_KEY)
        .await
        .ok()
        .flatten()
}

pub(crate) async fn save_deploy_lease<H: Host>(
    host: &H,
    state: &DeployLeaseState,
) -> Result<(), HostError> {
    store::put(host, NAMESPACE, DEPLOY_LEASE_KEY, state).await
}

fn state_from_body(body: &Value) -> Option<DeployLeaseState> {
    let state = body.get("state")?;
    if state.is_null() {
        return None;
    }
    serde_json::from_value(state.clone()).ok()
}

async fn save_body_state<H: Host>(host: &H, body: &Value) {
    if let Some(state) = state_from_body(body) {
        let _ = save_deploy_lease(host, &state).await;
    }
}

pub(crate) async fn fetch_deploy_lease<H: Host>(
    host: &H,
    config: &CloudflareConfig,
) -> Result<DeployLeaseState, HostError> {
    let url = lease_url(config);
    let request = HttpRequest {
        method: "GET".into(),
        url: url.clone(),
        headers: crate::api::auth_headers(config),
        body: None,
        timeout_ms: Some(DEPLOY_LEASE_TIMEOUT_MS),
    };
    let response: HttpResponse = call_json(host, services::HTTP, "request", &request).await?;
    crate::api::report_http_status(host, config, response.status).await;
    if response.status != 200 {
        return Err(HostError::new(
            "cloudflare_http",
            format!("GET {url} returned status {}", response.status),
        ));
    }
    let state: DeployLeaseState = serde_json::from_str(&response.body)
        .map_err(|error| HostError::new("cloudflare_decode", error.to_string()))?;
    save_deploy_lease(host, &state).await?;
    Ok(state)
}

async fn env_device_name<H: Host>(host: &H) -> Option<String> {
    for key in ["NACHO_DEVICE_NAME", "HOSTNAME"] {
        let Ok(Some(name)) = crate::identity::env(host, key).await else {
            continue;
        };
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_owned());
        }
    }
    None
}

async fn local_device_name<H: Host>(host: &H, config: &CloudflareConfig) -> String {
    if let Some(name) = env_device_name(host).await {
        return name;
    }
    let account = config.account.trim();
    if account.is_empty() {
        "Desktop".to_owned()
    } else {
        account.to_owned()
    }
}

async fn post_lease<H: Host, Req: Serialize>(
    host: &H,
    config: &CloudflareConfig,
    request: &Req,
) -> Result<HttpResponse, HostError> {
    crate::api::post_json_raw(host, config, &lease_url(config), request).await
}

fn acquired_outcome(body: &Value) -> Result<AcquireOutcome, HostError> {
    match body["status"].as_str() {
        Some("already_current") => Ok(AcquireOutcome::AlreadyCurrent),
        Some("acquired") => {
            let lease_id = body["lease_id"]
                .as_u64()
                .or_else(|| body["state"]["active"]["lease_id"].as_u64())
                .ok_or_else(|| {
                    HostError::new(
                        "cloudflare_decode",
                        "Deploy lease response missing lease_id.",
                    )
                })?;
            Ok(AcquireOutcome::Acquired(lease_id))
        }
        _ => Err(HostError::new(
            "cloudflare_decode",
            "Invalid deploy lease response.",
        )),
    }
}

fn conflict_outcome(body: &Value, url: &str) -> Result<AcquireOutcome, HostError> {
    let message = body["message"]
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty());
    match body["error"].as_str() {
        Some("lease_held") => {
            let derived = state_from_body(body)
                .as_ref()
                .and_then(|state| active_lease_message(state, now_ms()));
            let text = derived
                .or_else(|| message.map(str::to_owned))
                .unwrap_or_else(|| "Updating via another device…".to_owned());
            Ok(AcquireOutcome::Held(text))
        }
        Some("pool_busy") => Ok(AcquireOutcome::Busy(
            message
                .unwrap_or("Worker update deferred until idle.")
                .to_owned(),
        )),
        Some("update_cancelled") => Ok(AcquireOutcome::Cancelled(
            message.unwrap_or("Update cancelled.").to_owned(),
        )),
        Some("build_already_attempted") => Err(blocked()),
        _ => Err(crate::api::http_status_error(url, 409, &body.to_string())),
    }
}

pub(crate) async fn acquire_deploy_lease<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    target: &Target,
    interactive: bool,
) -> Result<AcquireOutcome, HostError> {
    let mut request = serde_json::json!({
        "action": "acquire",
        "device_name": local_device_name(host, config).await,
        "target_build_id": target.release.build_id,
        "target_sequence": target.release.sequence,
        "interactive": interactive,
        "wait_ms": 0,
    });
    if pause_active(
        interactive,
        config
            .observed
            .as_ref()
            .map(|o| o.capabilities.as_slice())
            .unwrap_or_default(),
    ) {
        request["pause_active"] = Value::Bool(true);
    }
    let response = post_lease(host, config, &request).await?;
    let body = serde_json::from_str::<Value>(&response.body).unwrap_or_default();
    save_body_state(host, &body).await;
    match response.status {
        200 => acquired_outcome(&body),
        409 => conflict_outcome(&body, &lease_url(config)),
        _ => Err(crate::api::http_status_error(
            &lease_url(config),
            response.status,
            &response.body,
        )),
    }
}

pub(crate) async fn finish_deploy_lease<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    lease_id: u64,
    outcome: &str,
    message: Option<&str>,
) -> Result<(), HostError> {
    let request = serde_json::json!({
        "action": "finish",
        "lease_id": lease_id,
        "outcome": outcome,
        "message": message,
    });
    let response = post_lease(host, config, &request).await?;
    let body = serde_json::from_str::<Value>(&response.body).unwrap_or_default();
    save_body_state(host, &body).await;
    if matches!(response.status, 200 | 409) {
        Ok(())
    } else {
        Err(crate::api::http_status_error(
            &lease_url(config),
            response.status,
            &response.body,
        ))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    Pending,
    Verified,
    DeployFailed,
    HealthMismatch,
    Incompatible,
    Stale,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Record {
    account_id: String,
    previous: Option<Observation>,
    pub target: Target,
    observed: Option<Observation>,
    outcome: Outcome,
    timestamp_ms: i64,
}

pub(crate) const BUSY: &str = "cloudflare_busy";
pub(crate) const CANCELLED: &str = "cloudflare_cancelled";

pub(crate) async fn locally_busy<H: Host>(host: &H) -> bool {
    let status = host
        .call(services::KERNEL_CONTROL, "status", serde_json::Value::Null)
        .await;
    if let Ok(value) = status {
        let count = value["active_work_count"].as_u64();
        let idle = value["is_idle"].as_bool();
        if count.is_some() || idle.is_some() {
            return idle == Some(false) || count.is_some_and(|n| n > 0);
        }
    }
    crate::cancel::has_active_turns()
}

async fn pool_busy<H: Host>(host: &H, config: &CloudflareConfig) -> bool {
    if !config
        .observed
        .as_ref()
        .is_some_and(|obs| obs.capabilities.iter().any(|cap| cap == "pool_busy_v1"))
    {
        return false;
    }
    let req = HttpRequest {
        method: "GET".into(),
        url: format!("{}/pool/busy", config.worker_url.trim_end_matches('/')),
        headers: crate::api::auth_headers(config),
        body: None,
        timeout_ms: Some(4_000),
    };
    let Ok(response): Result<HttpResponse, _> =
        call_json(host, services::HTTP, "request", &req).await
    else {
        return true;
    };
    match response.status {
        200 => !serde_json::from_str::<serde_json::Value>(&response.body)
            .is_ok_and(|value| value["busy"] == false),
        _ => true,
    }
}

fn blocked() -> HostError {
    HostError::new(
        "cloudflare_release",
        "This Worker build was already attempted. Check deployment health or select a newer release.",
    )
}

impl Record {
    pub async fn observe<H: Host>(
        host: &H,
        config: &mut CloudflareConfig,
    ) -> Result<(), HostError> {
        let probed = release::probe(host, config).await;
        Self::observe_with_probe(host, config, probed).await
    }

    pub async fn observe_with_probe<H: Host>(
        host: &H,
        config: &mut CloudflareConfig,
        probed: Option<Observation>,
    ) -> Result<(), HostError> {
        let mut current = probed.ok_or_else(release::unavailable)?;
        if let Some(account) = &config.account_id
            && let Some(mut last) =
                store::get::<Self, _>(host, NAMESPACE, &format!("deployment:{account}")).await?
            && current.release.as_ref() == Some(&last.target.release)
        {
            current.manifest_digest = Some(last.target.manifest_digest.clone());
            if last.outcome != Outcome::Verified {
                last.finish(host, Outcome::Verified, Some(current.clone()))
                    .await?;
            }
        }
        config.observe(current);
        Ok(())
    }

    pub async fn negotiate<H: Host>(
        host: &H,
        config: &mut CloudflareConfig,
        account: &str,
        target: Target,
    ) -> Result<Option<Self>, HostError> {
        let key = format!("deployment:{account}");
        let last = store::get::<Self, _>(host, NAMESPACE, &key).await?;
        let mut record = Self {
            account_id: account.to_owned(),
            previous: config.observed.clone().filter(Observation::compatible),
            target,
            observed: None,
            outcome: Outcome::Pending,
            timestamp_ms: now_ms(),
        };
        if !record.target.release.supported(&config.channel) {
            record.reject(host, Outcome::Incompatible).await?;
            return Err(HostError::new(
                "cloudflare_release",
                "Incompatible Worker release, channel or storage schema.",
            ));
        }
        if let Some(current) = config.observed.as_mut() {
            if current.release.as_ref() == Some(&record.target.release) {
                if current
                    .manifest_digest
                    .as_ref()
                    .is_some_and(|d| d != &record.target.manifest_digest)
                {
                    record.reject(host, Outcome::Stale).await?;
                    return Err(HostError::new(
                        "cloudflare_release",
                        "Worker build identity has a conflicting manifest digest.",
                    ));
                }
                current.manifest_digest = Some(record.target.manifest_digest.clone());
                return Ok(None);
            }
            if !current.allows(&record.target) {
                record.reject(host, Outcome::Stale).await?;
                return Err(HostError::new(
                    "cloudflare_release",
                    "Release is stale or would downgrade this Worker.",
                ));
            }
        }
        if let Some(prior) = last {
            if prior.target.release == record.target.release {
                return Err(blocked());
            }
            if !record.target.release.newer_than(&prior.target.release) {
                record.reject(host, Outcome::Stale).await?;
                return Err(blocked());
            }
            if record.previous.is_none() {
                record.previous = prior.known_good();
            }
        }
        Ok(Some(record))
    }

    fn known_good(self) -> Option<Observation> {
        if self.outcome == Outcome::Verified {
            self.observed
        } else {
            self.previous
        }
    }

    async fn reject<H: Host>(&mut self, host: &H, outcome: Outcome) -> Result<(), HostError> {
        self.outcome = outcome;
        let key = format!("rejected:{}", self.account_id);
        store::put(host, NAMESPACE, &key, self).await
    }

    async fn append<H: Host>(&self, host: &H) -> Result<u64, HostError> {
        let req = LogAppendReq {
            stream: format!(
                "runtime_cf:deploy:{}:{}",
                self.account_id, self.target.release.git_sha
            ),
            data: encode(self)?,
        };
        let claim: LogAppendRes = call_json(host, services::STORAGE, "log_append", &req).await?;
        Ok(claim.seq)
    }

    pub async fn claim_if_idle<H: Host>(
        &self,
        host: &H,
        config: &CloudflareConfig,
    ) -> Result<(), HostError> {
        if (!config.worker_url.is_empty() && pool_busy(host, config).await)
            || locally_busy(host).await
        {
            return Err(HostError::new(BUSY, "Worker update deferred until idle."));
        }
        self.claim(host).await
    }

    async fn claim<H: Host>(&self, host: &H) -> Result<(), HostError> {
        if self.append(host).await? != 1 {
            return Err(blocked());
        }
        let key = format!("deployment:{}", self.account_id);
        store::put(host, NAMESPACE, &key, self).await
    }

    pub async fn finish<H: Host>(
        &mut self,
        host: &H,
        outcome: Outcome,
        observed: Option<Observation>,
    ) -> Result<(), HostError> {
        self.observed = observed;
        self.outcome = outcome;
        self.timestamp_ms = now_ms();
        self.append(host).await?;
        let key = format!("deployment:{}", self.account_id);
        store::put(host, NAMESPACE, &key, self).await
    }
}

pub(crate) fn pause_active(interactive: bool, caps: &[String]) -> bool {
    interactive && caps.iter().any(|cap| cap == "pause_resume_updates_v1")
}
#[test]
fn only_interactive_capable_workers_pause() {
    let caps = ["pause_resume_updates_v1".to_owned()];
    assert!(pause_active(true, &caps));
    assert!(!pause_active(false, &caps));
    assert!(!pause_active(true, &[]));
}

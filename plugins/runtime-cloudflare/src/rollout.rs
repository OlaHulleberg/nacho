use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::services;
use nacho_contracts::storage::{LogAppendReq, LogAppendRes};
use serde::{Deserialize, Serialize};

use crate::api::CloudflareConfig;
use crate::host::{Host, HostError, call_json, encode};
use crate::manifest::NAMESPACE;
use crate::release::{self, Observation, Target, now_ms};
use crate::store;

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

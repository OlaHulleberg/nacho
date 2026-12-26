use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::projects::ShellRunRes;
use nacho_contracts::protocol::ParallelCall;
use nacho_contracts::services;
use nacho_contracts::timer::SleepReq;
use serde_json::Value;

use crate::api::CloudflareConfig;
use crate::cli::{self, Command};
use crate::deploy;
use crate::host::{Host, HostError, call_json, call_void, encode};
use crate::identity;
use crate::manifest::{NAMESPACE, PENDING_CONFIG_KEY};
use crate::release::{self, Observation, Release, Target};
use crate::rollout::{
    AcquireOutcome, BUSY, CANCELLED, Outcome, Record, acquire_deploy_lease, finish_deploy_lease,
};

pub(crate) const REQUIRED_WORKER_API: u32 = 6;
const HEALTH_RETRY_DELAYS_MS: &[u64] = &[300, 600, 1_000, 1_500, 2_000, 2_500];

pub(crate) struct Deployment {
    pub config: CloudflareConfig,
    pub changed: bool,
}

pub(crate) async fn deploy_new(
    host: &impl Host,
    mut config: CloudflareConfig,
) -> Result<CloudflareConfig, HostError> {
    let account = config.account_id.clone().ok_or_else(release::unavailable)?;
    crate::api::set_setup_phase(host, "Verifying Cloudflare Worker release...").await?;
    let bundle = deploy::verified_release(host, &account).await?;
    let mut record = Record::negotiate(host, &mut config, &account, bundle.target.clone())
        .await?
        .ok_or_else(release::unavailable)?;
    let files = stage_files(host, &mut config, &account, bundle).await?;
    crate::account::require_absent(host, &account).await?;
    crate::api::set_setup_phase(host, "Deploying Cloudflare Worker...").await?;
    record.claim_if_idle(host, &config).await?;
    let output = cli::run(host, &account, Command::Deploy(&files)).await;
    let Some(url) = output.as_deref().ok().and_then(workers_url) else {
        record.finish(host, Outcome::DeployFailed, None).await?;
        output?;
        return Err(HostError::new(
            "cloudflare_provision",
            "cf deploy returned no nacho-host-cf workers.dev URL.",
        ));
    };
    config.worker_url = url;
    crate::store::put(host, NAMESPACE, PENDING_CONFIG_KEY, &config).await?;
    Ok(config)
}

struct LeaseDeploy {
    account_id: String,
    target: Target,
    files: String,
    interactive: bool,
}

pub(crate) async fn update_existing<H: Host>(
    host: &H,
    mut config: CloudflareConfig,
    interactive: bool,
) -> Result<Deployment, HostError> {
    config.available = None;
    let health_req = release::health_request(&config, 10_000).ok_or_else(release::unavailable)?;
    let (account_id, bundle) =
        stage_saved_update(host, &mut config, health_req, interactive).await?;
    let Some(mut record) =
        Record::negotiate(host, &mut config, &account_id, bundle.target.clone()).await?
    else {
        return Ok(Deployment {
            config,
            changed: false,
        });
    };
    let files = stage_files(host, &mut config, &account_id, bundle).await?;
    if crate::rollout::cloud_updates(&config)
        || config
            .observed
            .as_ref()
            .is_some_and(|o| crate::rollout::pause_active(interactive, &o.capabilities))
    {
        return deploy_with_lease(
            host,
            config,
            LeaseDeploy {
                account_id,
                target: record.target.clone(),
                files,
                interactive,
            },
        )
        .await;
    }
    record.claim_if_idle(host, &config).await?;
    let output = cli::run(host, &account_id, Command::Deploy(&files)).await;
    verify(host, &mut config, &mut record, output.map(|_| ())).await?;
    Ok(Deployment {
        config,
        changed: true,
    })
}

async fn deploy_with_lease<H: Host>(
    host: &H,
    mut config: CloudflareConfig,
    deploy: LeaseDeploy,
) -> Result<Deployment, HostError> {
    cli::run(host, &deploy.account_id, Command::Version).await?;
    match acquire_deploy_lease(host, &config, &deploy.target, deploy.interactive).await? {
        AcquireOutcome::AlreadyCurrent => {
            Record::observe(host, &mut config).await?;
            if Record::negotiate(host, &mut config, &deploy.account_id, deploy.target)
                .await?
                .is_some()
            {
                return Err(HostError::new(
                    "cloudflare_health",
                    "Worker health did not confirm the signed release. Check deployment status before retrying.",
                ));
            }
            Ok(Deployment {
                config,
                changed: false,
            })
        }
        AcquireOutcome::Held(message) | AcquireOutcome::Busy(message) => {
            Err(HostError::new(BUSY, message))
        }
        AcquireOutcome::Cancelled(message) => Err(HostError::new(CANCELLED, message)),
        AcquireOutcome::Acquired(lease_id) => {
            let output = cli::deploy_verified(host, &deploy.account_id, &deploy.files).await;
            verify_leased(
                host,
                &mut config,
                lease_id,
                &deploy.target,
                output.map(|_| ()),
            )
            .await?;
            Ok(Deployment {
                config,
                changed: true,
            })
        }
    }
}

async fn verify_leased<H: Host>(
    host: &H,
    config: &mut CloudflareConfig,
    lease_id: u64,
    target: &Target,
    output: Result<(), HostError>,
) -> Result<(), HostError> {
    let observed = confirm_deployed_health(host, config, &target.release, output.is_ok()).await;
    if let Some(mut current) = observed.clone()
        && current.release.as_ref() == Some(&target.release)
    {
        current.manifest_digest = Some(target.manifest_digest.clone());
        config.observe(current);
        let _ = finish_deploy_lease(host, config, lease_id, "verified", None).await;
        return Ok(());
    }
    let (outcome, message) = match output.as_ref().err() {
        Some(error) => ("deploy_failed", Some(error.message.clone())),
        None => (
            "health_mismatch",
            Some("Worker health did not confirm the signed release.".to_owned()),
        ),
    };
    let _ = finish_deploy_lease(host, config, lease_id, outcome, message.as_deref()).await;
    output?;
    Err(HostError::new(
        "cloudflare_health",
        "Worker health did not confirm the signed release. Check deployment status before retrying.",
    ))
}

async fn stage_saved_update<H: Host>(
    host: &H,
    config: &mut CloudflareConfig,
    health_req: HttpRequest,
    interactive: bool,
) -> Result<(String, deploy::VerifiedRelease), HostError> {
    let account_id = identity::resolve_saved_account(host, config).await?;
    let prepared = deploy::prepare_sums(host).await?;
    let whoami_req = cli::build_request(&account_id, &Command::Whoami);
    let calls = vec![
        ParallelCall {
            service: services::SHELL_LOCAL.to_owned(),
            method: "run".to_owned(),
            input: encode(&whoami_req)?,
        },
        ParallelCall {
            service: services::HTTP.to_owned(),
            method: "request".to_owned(),
            input: encode(&health_req)?,
        },
        ParallelCall {
            service: services::HTTP.to_owned(),
            method: "request".to_owned(),
            input: encode(&prepared.request)?,
        },
    ];
    let Ok(results) = call_json::<_, _, Vec<Result<Value, String>>>(
        host,
        services::KERNEL_CONTROL,
        "call_parallel",
        &calls,
    )
    .await
    else {
        let account = identity::resolve(host, Some(config), interactive).await?;
        let bundle = deploy::verified_release(host, &account.id).await?;
        Record::observe(host, config).await?;
        return Ok((account.id, bundle));
    };
    finish_parallel_stage(host, config, prepared, results, interactive).await
}

async fn finish_parallel_stage<H: Host>(
    host: &H,
    config: &mut CloudflareConfig,
    prepared: deploy::PreparedSums,
    results: Vec<Result<Value, String>>,
    interactive: bool,
) -> Result<(String, deploy::VerifiedRelease), HostError> {
    let account_id = config.account_id.clone().unwrap_or_default();
    let mut iter = results.into_iter();
    let whoami_ok = iter
        .next()
        .and_then(Result::ok)
        .and_then(|val| serde_json::from_value::<ShellRunRes>(val).ok())
        .and_then(|res| cli::finish_output(&Command::Whoami, res).ok())
        .and_then(|out| identity::select_saved_whoami(&out, &account_id).ok());
    if whoami_ok.is_none() {
        let _ = identity::resolve(host, Some(config), interactive).await?;
    }
    let observed = iter
        .next()
        .and_then(Result::ok)
        .and_then(|val| serde_json::from_value::<HttpResponse>(val).ok())
        .and_then(release::parse_health);
    Record::observe_with_probe(host, config, observed).await?;
    let sums_resp = iter
        .next()
        .and_then(Result::ok)
        .and_then(|val| serde_json::from_value::<HttpResponse>(val).ok())
        .ok_or_else(|| HostError::new("cloudflare_bundle", "Worker release download failed."))?;
    let bundle = deploy::finish_verified_release(host, &account_id, prepared, sums_resp).await?;
    Ok((account_id, bundle))
}

async fn stage_files(
    host: &impl Host,
    config: &mut CloudflareConfig,
    account: &str,
    mut bundle: deploy::VerifiedRelease,
) -> Result<String, HostError> {
    let r2 = match config.r2 {
        Some(enabled) => enabled,
        None => match cli::run(host, account, Command::Buckets).await {
            Ok(_) => true,
            Err(err) if err.code == "no_r2" => false,
            Err(err) => {
                return Err(HostError::new(
                    err.code,
                    "Cannot verify R2 access. No changes were made.",
                ));
            }
        },
    };
    config.r2 = Some(r2);
    bundle.files(host, if r2 { "r2" } else { "isolate" }).await
}

pub(crate) async fn verify_enrollment(
    host: &impl Host,
    config: &mut CloudflareConfig,
) -> Result<(), HostError> {
    if let Some(pending) =
        crate::store::get::<CloudflareConfig, _>(host, NAMESPACE, PENDING_CONFIG_KEY).await?
        && pending.worker_url == config.worker_url
        && pending.account_id == config.account_id
    {
        let account = config
            .account_id
            .as_deref()
            .ok_or_else(release::unavailable)?;
        let key = format!("deployment:{account}");
        let mut record = crate::store::get(host, NAMESPACE, &key)
            .await?
            .ok_or_else(release::unavailable)?;
        return verify(host, config, &mut record, Ok(())).await;
    }
    Record::observe(host, config).await
}

async fn confirm_deployed_health<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    target: &Release,
    deploy_ok: bool,
) -> Option<Observation> {
    let mut observed = release::probe(host, config).await;
    if !deploy_ok
        || observed
            .as_ref()
            .is_some_and(|obs| obs.release.as_ref() == Some(target))
    {
        return observed;
    }
    for &delay_ms in HEALTH_RETRY_DELAYS_MS {
        if call_void(host, services::TIMER, "sleep", &SleepReq { delay_ms })
            .await
            .is_err()
        {
            break;
        }
        observed = release::probe(host, config).await;
        if observed
            .as_ref()
            .is_some_and(|obs| obs.release.as_ref() == Some(target))
        {
            return observed;
        }
    }
    observed
}

async fn verify<H: Host>(
    host: &H,
    config: &mut CloudflareConfig,
    record: &mut Record,
    output: Result<(), HostError>,
) -> Result<(), HostError> {
    let observed =
        confirm_deployed_health(host, config, &record.target.release, output.is_ok()).await;
    if let Some(mut current) = observed.clone()
        && current.release.as_ref() == Some(&record.target.release)
    {
        current.manifest_digest = Some(record.target.manifest_digest.clone());
        config.observe(current);
        return record
            .finish(host, Outcome::Verified, config.observed.clone())
            .await;
    }
    let outcome = if output.is_err() {
        Outcome::DeployFailed
    } else {
        Outcome::HealthMismatch
    };
    record.finish(host, outcome, observed).await?;
    output?;
    Err(HostError::new(
        "cloudflare_health",
        "Worker health did not confirm the signed release. Check deployment status before retrying.",
    ))
}

pub(crate) fn generate_token() -> Result<String, HostError> {
    let mut bytes = [0_u8; 32];
    getrandom::fill(&mut bytes)
        .map_err(|_| HostError::new("cloudflare_provision", "Could not generate Worker secret."))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

pub(crate) fn workers_url(output: &str) -> Option<String> {
    const PREFIX: &str = "https://nacho-host-cf.";
    output.split_whitespace().find_map(|word| {
        let url = word.trim_matches(|c: char| ",.;()[]\"'/".contains(c));
        let subdomain = url.strip_prefix(PREFIX)?.strip_suffix(".workers.dev")?;
        (!subdomain.is_empty()
            && subdomain.len() <= 63
            && subdomain
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-'))
        .then(|| url.to_owned())
    })
}

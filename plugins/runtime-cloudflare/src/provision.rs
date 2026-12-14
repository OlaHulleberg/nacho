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
use crate::release::{self, Observation, Release};
use crate::rollout::{Outcome, Record};

pub(crate) const REQUIRED_WORKER_API: u32 = 5;
const HEALTH_RETRY_DELAYS_MS: &[u64] = &[300, 600, 1_000, 1_500, 2_000, 2_500];

pub(crate) struct Deployment {
    pub config: CloudflareConfig,
    pub changed: bool,
}

pub(crate) async fn deploy_worker<H: Host>(
    host: &H,
    existing: Option<CloudflareConfig>,
    interactive: bool,
) -> Result<Deployment, HostError> {
    if let Some(config) = existing {
        return update_existing(host, config, interactive).await;
    }
    let account = identity::resolve(host, None, interactive).await?;
    let config = CloudflareConfig {
        worker_url: String::new(),
        device_id: None,
        deployment_id: Some(account.id.clone()),
        api_token: None,
        account: account.name,
        account_id: Some(account.id.clone()),
        r2: None,
        worker_api: 0,
        observed: None,
        available: None,
        channel: release::default_channel(),
    };
    prepare(host, config, &account.id, false).await
}

pub(crate) async fn deploy_new(
    host: &impl Host,
    config: CloudflareConfig,
) -> Result<Deployment, HostError> {
    let account = config.account_id.clone().ok_or_else(release::unavailable)?;
    prepare(host, config, &account, true).await
}

async fn prepare(
    host: &impl Host,
    mut config: CloudflareConfig,
    account: &str,
    require_sync: bool,
) -> Result<Deployment, HostError> {
    let initial = config.worker_url.is_empty();
    if initial {
        crate::api::set_setup_phase(host, "Verifying Cloudflare Worker release...").await?;
    }
    let bundle = deploy::verified_release(host, account).await?;
    if require_sync && bundle.target.release.worker_api < 6 {
        return Err(release::unavailable());
    }
    config.account_id = Some(account.to_owned());
    config
        .deployment_id
        .get_or_insert_with(|| account.to_owned());
    config.available = None;
    if !initial {
        Record::observe(host, &mut config).await?;
    }
    let Some(record) = Record::negotiate(host, &mut config, account, bundle.target.clone()).await?
    else {
        return Ok(Deployment {
            config,
            changed: false,
        });
    };
    deploy(host, config, account, bundle, record).await
}

async fn update_existing<H: Host>(
    host: &H,
    mut config: CloudflareConfig,
    interactive: bool,
) -> Result<Deployment, HostError> {
    config.available = None;
    let (account_id, bundle) = if config.account_id.is_some()
        && let Some(health_req) = release::health_request(&config, 10_000)
    {
        stage_saved_update(host, &mut config, health_req, interactive).await?
    } else {
        let account = identity::resolve(host, Some(&config), interactive).await?;
        config.account_id = Some(account.id.clone());
        let bundle = deploy::verified_release(host, &account.id).await?;
        Record::observe(host, &mut config).await?;
        (account.id, bundle)
    };
    config
        .deployment_id
        .get_or_insert_with(|| account_id.clone());
    let Some(record) =
        Record::negotiate(host, &mut config, &account_id, bundle.target.clone()).await?
    else {
        return Ok(Deployment {
            config,
            changed: false,
        });
    };
    deploy(host, config, &account_id, bundle, record).await
}

async fn stage_saved_update<H: Host>(
    host: &H,
    config: &mut CloudflareConfig,
    health_req: HttpRequest,
    interactive: bool,
) -> Result<(String, deploy::VerifiedRelease), HostError> {
    let account_id = identity::resolve_saved_account(host, config).await?;
    config.account_id = Some(account_id.clone());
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

async fn deploy<H: Host>(
    host: &H,
    mut config: CloudflareConfig,
    account: &str,
    mut bundle: deploy::VerifiedRelease,
    mut record: Record,
) -> Result<Deployment, HostError> {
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
    let files = bundle
        .files(host, if r2 { "r2" } else { "isolate" })
        .await?;
    let initial = config.worker_url.is_empty();
    if initial {
        crate::account::require_absent(host, account).await?;
        config.api_token = Some(generate_token()?);
        crate::api::set_setup_phase(host, "Deploying Cloudflare Worker...").await?;
    }
    record.claim_if_idle(host, &config).await?;
    let token = if initial {
        config.api_token.as_deref()
    } else {
        None
    };
    let output = cli::run(host, account, Command::Deploy(&files, token)).await;
    verify(host, &mut config, &mut record, output).await?;
    Ok(Deployment {
        config,
        changed: true,
    })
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
    output: Result<String, HostError>,
) -> Result<(), HostError> {
    if config.worker_url.is_empty() {
        if let Some(url) = output.as_deref().ok().and_then(workers_url) {
            config.worker_url = url;
            crate::store::put(host, NAMESPACE, PENDING_CONFIG_KEY, config).await?;
        } else {
            record.finish(host, Outcome::DeployFailed, None).await?;
            output?;
            return Err(HostError::new(
                "cloudflare_provision",
                "cf deploy returned no nacho-host-cf workers.dev URL.",
            ));
        }
    }
    let observed = confirm_deployed_health(host, config, &record.target.release, output.is_ok()).await;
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

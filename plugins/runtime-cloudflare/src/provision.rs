use crate::api::CloudflareConfig;
use crate::cli::{self, Command};
use crate::deploy;
use crate::host::{Host, HostError};
use crate::identity;
use crate::manifest::{NAMESPACE, PENDING_CONFIG_KEY};
use crate::release;
use crate::rollout::{Outcome, Record};

pub(crate) const REQUIRED_WORKER_API: u32 = 5;

pub(crate) struct Deployment {
    pub config: CloudflareConfig,
    pub changed: bool,
}

pub(crate) async fn deploy_worker<H: Host>(
    host: &H,
    existing: Option<CloudflareConfig>,
    interactive: bool,
) -> Result<Deployment, HostError> {
    let account = identity::resolve(host, existing.as_ref(), interactive).await?;
    let initial = existing.is_none();
    if initial {
        crate::api::set_setup_phase(host, "Verifying Cloudflare Worker release...").await?;
    }
    let bundle = deploy::verified_release(host, &account.id).await?;
    let mut config = existing.unwrap_or_else(|| CloudflareConfig {
        worker_url: String::new(),
        api_token: None,
        account: account.name,
        account_id: None,
        r2: None,
        worker_api: 0,
        observed: None,
        available: None,
        channel: release::default_channel(),
    });
    config.account_id = Some(account.id.clone());
    config.available = None;
    if !initial {
        Record::observe(host, &mut config).await?;
    }
    let Some(record) =
        Record::negotiate(host, &mut config, &account.id, bundle.target.clone()).await?
    else {
        return Ok(Deployment {
            config,
            changed: false,
        });
    };
    deploy(host, config, &account.id, bundle, record).await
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
        None => cli::run(host, account, Command::Buckets).await.is_ok(),
    };
    config.r2 = Some(r2);
    let files = bundle
        .files(host, if r2 { "r2" } else { "isolate" })
        .await?;
    let initial = config.worker_url.is_empty();
    if initial {
        config.api_token = Some(generate_token()?);
        crate::api::set_setup_phase(host, "Deploying Cloudflare Worker...").await?;
    } else {
        let live = release::probe(host, &config)
            .await
            .ok_or_else(release::unavailable)?;
        if config
            .observed
            .as_ref()
            .is_none_or(|old| old.worker_api != live.worker_api || old.release != live.release)
        {
            return Err(HostError::new(
                "cloudflare_release",
                "Worker changed while staging. Check for updates again.",
            ));
        }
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
    let observed = release::probe(host, config).await;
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

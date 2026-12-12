use crate::api::CloudflareConfig;
use crate::cli::{self, Command};
use crate::deploy;
use crate::host::{Host, HostError};
use crate::identity;

pub(crate) const REQUIRED_WORKER_API: u32 = 5;

pub(crate) async fn deploy_worker<H: Host>(
    host: &H,
    existing: Option<CloudflareConfig>,
    interactive: bool,
) -> Result<CloudflareConfig, HostError> {
    let account = identity::resolve(host, existing.as_ref(), interactive).await?;
    crate::api::set_setup_phase(host, "Verifying Cloudflare Worker release...").await?;
    let r2 = match existing.as_ref().and_then(|config| config.r2) {
        Some(enabled) => enabled,
        None => cli::run(host, &account.id, Command::Buckets).await.is_ok(),
    };
    let variant = if r2 { "r2" } else { "isolate" };
    let files = deploy::verified_files(host, &account.id, variant).await?;
    let initial = existing.is_none().then(generate_token).transpose()?;
    crate::api::set_setup_phase(host, "Deploying Cloudflare Worker...").await?;
    let output = cli::run(
        host,
        &account.id,
        Command::Deploy(&files, initial.as_deref()),
    )
    .await?;
    let url = workers_url(&output);
    let mut config = match existing {
        Some(mut config) => {
            if let Some(url) = url {
                config.worker_url = url;
            }
            config
        }
        None => CloudflareConfig {
            worker_url: url.ok_or_else(|| {
                HostError::new(
                    "cloudflare_provision",
                    "cf deploy returned no nacho-host-cf workers.dev URL.",
                )
            })?,
            api_token: initial,
            account: account.name,
            account_id: None,
            r2: None,
            worker_api: REQUIRED_WORKER_API,
        },
    };
    config.account_id = Some(account.id);
    config.r2 = Some(r2);
    config.worker_api = REQUIRED_WORKER_API;
    Ok(config)
}

fn generate_token() -> Result<String, HostError> {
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

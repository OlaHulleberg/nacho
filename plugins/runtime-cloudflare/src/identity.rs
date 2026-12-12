use nacho_contracts::{
    providers::{ReadEnvKeyReq, ReadEnvKeyRes},
    services,
};
use serde::Deserialize;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use crate::api::CloudflareConfig;
use crate::cli::{self, Command};
use crate::host::{Host, HostError, call_json};

#[derive(Deserialize)]
pub(crate) struct Account {
    pub id: String,
    pub name: String,
}

#[derive(Deserialize)]
struct Profile {
    name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Whoami {
    authenticated: bool,
    token_valid: Option<bool>,
    expires_at: Option<String>,
    scopes: Option<Vec<String>>,
    profile: Profile,
    email: Option<String>,
    #[serde(default)]
    accounts: Vec<Account>,
}

impl Whoami {
    fn valid(&self) -> bool {
        self.authenticated
            && self.token_valid == Some(true)
            && self.expires_at.as_deref().is_none_or(|expiry| {
                OffsetDateTime::parse(expiry, &Rfc3339)
                    .is_ok_and(|time| time > OffsetDateTime::now_utc())
            })
            && self.scopes.as_ref().is_none_or(|scopes| {
                scopes.iter().any(|scope| {
                    matches!(scope.as_str(), "workers_scripts:write" | "workers:write")
                })
            })
    }

    fn select(self, expected: &str, legacy: Option<&str>) -> Result<Account, HostError> {
        if expected.is_empty() && self.accounts.len() != 1 {
            return Err(HostError::new(
                "cloudflare_account",
                "Select one accessible account with CLOUDFLARE_ACCOUNT_ID.",
            ));
        }
        let account = self
            .accounts
            .into_iter()
            .find(|account| {
                valid_id(&account.id) && (expected.is_empty() || expected == account.id)
            })
            .ok_or_else(mismatch)?;
        if let Some(label) = legacy
            && label != account.id
            && label != account.name
            && Some(label) != self.email.as_deref()
        {
            return Err(mismatch());
        }
        Ok(account)
    }
}

fn valid_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn mismatch() -> HostError {
    HostError::new(
        "cloudflare_account",
        "Cloudflare account mismatch. Check CLOUDFLARE_ACCOUNT_ID and the default cf profile.",
    )
}

pub(crate) async fn env<H: Host>(host: &H, name: &str) -> Result<Option<String>, HostError> {
    let request = ReadEnvKeyReq {
        env_var: name.to_owned(),
    };
    let response: ReadEnvKeyRes = call_json(host, services::ENV, "read_env_key", &request).await?;
    Ok(response.value)
}

async fn whoami<H: Host>(host: &H, expected: &str) -> Result<Whoami, HostError> {
    let output = cli::run(host, expected, Command::Whoami).await?;
    let identity: Whoami = serde_json::from_str(&output)
        .map_err(|_| HostError::new("cloudflare_auth", "Invalid cf auth whoami JSON."))?;
    if identity.profile.name != "default" {
        return Err(mismatch());
    }
    Ok(identity)
}

pub(crate) async fn resolve<H: Host>(
    host: &H,
    existing: Option<&CloudflareConfig>,
    interactive: bool,
) -> Result<Account, HostError> {
    let configured = env(host, "CLOUDFLARE_ACCOUNT_ID").await?;
    let saved = existing.and_then(|config| config.account_id.as_deref());
    if saved
        .zip(configured.as_deref())
        .is_some_and(|(a, b)| a != b)
    {
        return Err(mismatch());
    }
    let expected = saved.or(configured.as_deref());
    if expected.is_some_and(|id| !valid_id(id)) {
        return Err(mismatch());
    }
    if existing.is_some() && expected.is_none() {
        return Err(HostError::new(
            "cloudflare_account",
            "Set CLOUDFLARE_ACCOUNT_ID to confirm the account for this legacy deployment.",
        ));
    }
    let expected = expected.unwrap_or_default();
    let mut identity = whoami(host, expected).await?;
    if !identity.valid() && interactive {
        cli::run(host, expected, Command::Login).await?;
        identity = whoami(host, expected).await?;
    }
    if !identity.valid() {
        return Err(HostError::new(
            "cloudflare_auth",
            "Cloudflare authorization expired or lacks Worker write access. Sign in again or replace CLOUDFLARE_API_TOKEN.",
        ));
    }
    let legacy = existing
        .filter(|config| config.account_id.is_none())
        .map(|config| config.account.as_str());
    identity.select(expected, legacy)
}

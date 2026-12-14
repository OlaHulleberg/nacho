use nacho_contracts::{
    providers::{ReadEnvKeyReq, ReadEnvKeyRes},
    services,
};
use serde::Deserialize;
use serde_json::Value;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use crate::api::CloudflareConfig;
use crate::cli::{self, Command};
use crate::host::{Host, HostError, call_json};
use crate::manifest::{CONFIG_KEY, NAMESPACE};

#[derive(Deserialize)]
pub(crate) struct Account {
    pub id: String,
    pub name: String,
    email: Option<String>,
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
            && Some(label) != account.email.as_deref()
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
    parse_whoami(&output)
}

fn parse_whoami(output: &str) -> Result<Whoami, HostError> {
    let identity: Whoami = serde_json::from_str(output)
        .map_err(|_| HostError::new("cloudflare_auth", "Invalid cf auth whoami JSON."))?;
    if identity.profile.name != "default" {
        return Err(mismatch());
    }
    Ok(identity)
}

pub(crate) fn select_saved_whoami(output: &str, expected: &str) -> Result<Account, HostError> {
    let identity = parse_whoami(output)?;
    if !identity.valid() {
        return Err(HostError::new(
            "cloudflare_auth",
            "Cloudflare authorization expired or lacks Worker write access. Sign in again or replace CLOUDFLARE_API_TOKEN.",
        ));
    }
    identity.select(expected, None)
}

pub(crate) async fn resolve_saved_account<H: Host>(
    host: &H,
    existing: &CloudflareConfig,
) -> Result<String, HostError> {
    let configured = env(host, "CLOUDFLARE_ACCOUNT_ID").await?;
    if let Some(saved) = existing.account_id.as_deref() {
        if configured.as_deref().is_some_and(|env_id| env_id != saved) || !valid_id(saved) {
            return Err(mismatch());
        }
        return Ok(saved.to_owned());
    }
    resolve(host, Some(existing), false)
        .await
        .map(|account| account.id)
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
    let Some(legacy) = existing.filter(|config| config.account_id.is_none()) else {
        return identity.select(expected, None);
    };
    let account = if expected.is_empty() {
        legacy_account(host, identity, &legacy.account).await?
    } else {
        identity.select(expected, Some(&legacy.account))?
    };
    remember(host, legacy, &account.id).await?;
    Ok(account)
}

fn ambiguous() -> HostError {
    HostError::new(
        "cloudflare_account",
        "Set CLOUDFLARE_ACCOUNT_ID to confirm the account for this legacy deployment.",
    )
}

async fn legacy_account<H: Host>(
    host: &H,
    identity: Whoami,
    label: &str,
) -> Result<Account, HostError> {
    if valid_id(label) {
        return identity.select(label, None);
    }
    if identity.accounts.len() <= 1 {
        return identity.select("", None);
    }
    if label.contains('@') {
        let mut matching = identity.accounts.iter().filter(|a| {
            a.email
                .as_deref()
                .is_some_and(|email| email.eq_ignore_ascii_case(label))
        });
        if let Some(account) = matching.next()
            && matching.next().is_none()
            && valid_id(&account.id)
        {
            let id = account.id.clone();
            return identity.select(&id, None);
        }
    }
    let mut owner = None;
    for account in identity.accounts {
        if !valid_id(&account.id) {
            return Err(mismatch());
        }
        if has_worker(host, &account.id).await.ok_or_else(ambiguous)?
            && owner.replace(account).is_some()
        {
            return Err(ambiguous());
        }
    }
    owner.ok_or_else(ambiguous)
}

async fn has_worker<H: Host>(host: &H, account: &str) -> Option<bool> {
    let output = cli::run(host, account, Command::Workers).await.ok()?;
    let response: Value = serde_json::from_str(&output).ok()?;
    if response["success"] == false {
        return None;
    }
    let result = response.get("result").unwrap_or(&response);
    let rows = result.get("workers").unwrap_or(result).as_array()?;
    for row in rows {
        if row["name"].as_str()? == "nacho-host-cf" {
            return Some(true);
        }
    }
    if response["result_info"]["total_pages"].as_u64().unwrap_or(1) > 1 || rows.len() >= 100 {
        return None;
    }
    Some(false)
}

async fn remember<H: Host>(host: &H, config: &CloudflareConfig, id: &str) -> Result<(), HostError> {
    let Some(saved) = crate::store::get::<Value, _>(host, NAMESPACE, CONFIG_KEY).await? else {
        return Ok(());
    };
    if saved["account"] != config.account
        || saved["worker_url"] != config.worker_url
        || saved["api_token"].as_str() != config.api_token.as_deref()
    {
        return Err(mismatch());
    }
    if saved["account_id"] == id {
        return Ok(());
    }
    let mut updated = saved.clone();
    updated["account_id"] = id.into();
    if !saved["account_id"].is_null() {
        return Err(mismatch());
    }
    let request = nacho_contracts::storage::KvComparePutReq {
        expected: Some(saved),
        write: nacho_contracts::storage::KvPutReq {
            namespace: NAMESPACE.into(),
            key: CONFIG_KEY.into(),
            value: updated,
        },
    };
    if !call_json::<_, _, bool>(host, services::STORAGE, "kv_compare_put", &request).await? {
        return Err(mismatch());
    }
    Ok(())
}

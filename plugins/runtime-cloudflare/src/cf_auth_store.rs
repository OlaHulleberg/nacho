use std::collections::BTreeMap;

use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::projects::{
    LocalFsReadReq, LocalFsReadRes, LocalFsWriteReq, ShellRunReq, ShellRunRes,
};
use nacho_contracts::providers::{ReadEnvKeyReq, ReadEnvKeyRes};
use nacho_contracts::services;
use serde::Deserialize;
use serde_json::Value;

use crate::host::{Host, HostError, call_json, call_void};
use crate::provision;
use crate::wrangler_config::{
    self, CfEnv, WranglerConfigLocation, format_iso8601_utc, is_expiration_time_expired,
    now_epoch_secs, parse_shell_env_output, shell_env_probe_command, update_wrangler_toml,
    wrangler_config_candidates,
};

const DEFAULT_CF_API_BASE: &str = "https://api.cloudflare.com/client/v4";
const DEFAULT_CF_OAUTH_TOKEN_URL: &str = "https://dash.cloudflare.com/oauth2/token";
const WRANGLER_OAUTH_CLIENT_ID: &str = "54d11594-84e4-41aa-b438-e81b8fa78ee7";
const ENV_PROBE_TIMEOUT_MS: u64 = 5_000;
const WHOAMI_REFRESH_TIMEOUT_MS: u64 = 30_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CfCredentials {
    pub token: String,
    pub refresh_token: Option<String>,
    pub expiration_time: Option<String>,
    pub account_id: Option<String>,
    pub config_location: Option<WranglerConfigLocation>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CfAccount {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Deserialize)]
struct OAuthTokenRes {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    expires_in: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct CfAccountsResp {
    #[serde(default)]
    success: bool,
    #[serde(default)]
    result: Vec<CfAccountItem>,
}

#[derive(Debug, Deserialize)]
struct CfAccountItem {
    id: String,
    #[serde(default)]
    name: String,
}

pub(crate) async fn read_env_var<H: Host>(host: &H, name: &str) -> Option<String> {
    let req = ReadEnvKeyReq {
        env_var: name.to_owned(),
    };
    let res: ReadEnvKeyRes = call_json(host, services::ENV, "read_env_key", &req)
        .await
        .ok()?;
    res.value
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

pub(crate) async fn api_base<H: Host>(host: &H) -> String {
    read_env_var(host, "NACHO_CF_API_BASE")
        .await
        .unwrap_or_else(|| DEFAULT_CF_API_BASE.to_owned())
        .trim_end_matches('/')
        .to_owned()
}

pub(crate) async fn oauth_token_url<H: Host>(host: &H) -> String {
    read_env_var(host, "NACHO_CF_OAUTH_TOKEN_URL")
        .await
        .unwrap_or_else(|| DEFAULT_CF_OAUTH_TOKEN_URL.to_owned())
}

#[cfg(test)]
pub(crate) fn parse_wrangler_toml(content: &str) -> Option<CfCredentials> {
    wrangler_config::parse_wrangler_toml(content, None)
}

pub(crate) async fn load_credentials<H: Host>(host: &H) -> Option<CfCredentials> {
    let mut env = load_env_from_service(host).await;
    if let Some(creds) = env_token_credentials(&env) {
        return Some(creds);
    }
    let mut shell_probed = false;
    if !env.has_path_hints() {
        env.merge(load_env_from_shell(host).await);
        shell_probed = true;
        if let Some(creds) = env_token_credentials(&env) {
            return Some(creds);
        }
    }
    if let Some(creds) = load_wrangler_creds_with_refresh(host, &env).await {
        return Some(creds);
    }
    if !shell_probed {
        env.merge(load_env_from_shell(host).await);
        if let Some(creds) = env_token_credentials(&env) {
            return Some(creds);
        }
        if let Some(creds) = load_wrangler_creds_with_refresh(host, &env).await {
            return Some(creds);
        }
    }
    if run_wrangler_whoami(host).await {
        return scan_wrangler_candidates(host, &env).await.into_creds();
    }
    None
}

fn env_token_credentials(env: &CfEnv) -> Option<CfCredentials> {
    let token = env.api_token.clone()?;
    Some(CfCredentials {
        token,
        refresh_token: None,
        expiration_time: None,
        account_id: env.account_id.clone(),
        config_location: None,
    })
}

async fn load_env_from_service<H: Host>(host: &H) -> CfEnv {
    let primary_token = read_env_var(host, "CLOUDFLARE_API_TOKEN").await;
    let api_token = match primary_token {
        Some(tok) => Some(tok),
        None => read_env_var(host, "CF_API_TOKEN").await,
    };
    CfEnv {
        api_token,
        account_id: read_env_var(host, "CLOUDFLARE_ACCOUNT_ID").await,
        wrangler_config_path: read_env_var(host, "NACHO_WRANGLER_CONFIG_PATH").await,
        wrangler_home: read_env_var(host, "WRANGLER_HOME").await,
        xdg_config_home: read_env_var(host, "XDG_CONFIG_HOME").await,
        home: read_env_var(host, "HOME").await,
        appdata: read_env_var(host, "APPDATA").await,
        userprofile: read_env_var(host, "USERPROFILE").await,
    }
}

async fn load_env_from_shell<H: Host>(host: &H) -> CfEnv {
    let req = ShellRunReq {
        cwd: ".".to_owned(),
        command: shell_env_probe_command().to_owned(),
        timeout_ms: Some(ENV_PROBE_TIMEOUT_MS),
        session_id: None,
        stdin: None,
    };
    let Ok(res) = call_json::<_, _, ShellRunRes>(host, services::SHELL_LOCAL, "run", &req).await
    else {
        return CfEnv::default();
    };
    if res.exit_code != 0 {
        return CfEnv::default();
    }
    parse_shell_env_output(&res.stdout)
}

enum WranglerScanOutcome {
    Fresh(CfCredentials),
    Expired(CfCredentials),
    Missing,
}

impl WranglerScanOutcome {
    fn into_creds(self) -> Option<CfCredentials> {
        match self {
            Self::Fresh(c) | Self::Expired(c) => Some(c),
            Self::Missing => None,
        }
    }
}

async fn load_wrangler_creds_with_refresh<H: Host>(
    host: &H,
    env: &CfEnv,
) -> Option<CfCredentials> {
    match scan_wrangler_candidates(host, env).await {
        WranglerScanOutcome::Fresh(creds) => Some(creds),
        WranglerScanOutcome::Expired(expired) => match refresh_credentials(host, &expired).await {
            Some(refreshed) => Some(refreshed),
            None => Some(expired),
        },
        WranglerScanOutcome::Missing => None,
    }
}

async fn scan_wrangler_candidates<H: Host>(host: &H, env: &CfEnv) -> WranglerScanOutcome {
    let now = now_epoch_secs();
    let mut expired_fallback = None;
    for loc in wrangler_config_candidates(env) {
        let Some(creds) = read_wrangler_config_at(host, &loc, env.account_id.clone()).await else {
            continue;
        };
        if !is_expiration_time_expired(creds.expiration_time.as_deref(), now) {
            return WranglerScanOutcome::Fresh(creds);
        }
        if expired_fallback.is_none() {
            expired_fallback = Some(creds);
        }
    }
    expired_fallback.map_or(WranglerScanOutcome::Missing, WranglerScanOutcome::Expired)
}

async fn read_wrangler_config_at<H: Host>(
    host: &H,
    loc: &WranglerConfigLocation,
    account_id: Option<String>,
) -> Option<CfCredentials> {
    let content = read_config_file(host, loc).await?;
    let mut creds = wrangler_config::parse_wrangler_toml(&content, account_id)?;
    creds.config_location = Some(loc.clone());
    Some(creds)
}

async fn read_config_file<H: Host>(host: &H, loc: &WranglerConfigLocation) -> Option<String> {
    let req = LocalFsReadReq {
        root: loc.root.clone(),
        path: loc.rel_path.clone(),
        start_line: None,
        end_line: None,
        full: true,
    };
    let res: LocalFsReadRes = call_json(host, services::FS_LOCAL, "read", &req)
        .await
        .ok()?;
    Some(res.content)
}

pub(crate) async fn refresh_credentials<H: Host>(
    host: &H,
    creds: &CfCredentials,
) -> Option<CfCredentials> {
    if let Some(refreshed) = refresh_via_oauth_http(host, creds).await {
        return Some(refreshed);
    }
    refresh_via_wrangler_whoami(host, creds).await
}

async fn refresh_via_oauth_http<H: Host>(
    host: &H,
    creds: &CfCredentials,
) -> Option<CfCredentials> {
    let rt = creds.refresh_token.as_deref()?;
    let mut headers = BTreeMap::new();
    headers.insert(
        "content-type".to_owned(),
        "application/x-www-form-urlencoded".to_owned(),
    );
    let body = format!(
        "grant_type=refresh_token&refresh_token={}&client_id={WRANGLER_OAUTH_CLIENT_ID}",
        percent_encode_component(rt)
    );
    let req = HttpRequest {
        method: "POST".to_owned(),
        url: oauth_token_url(host).await,
        headers,
        body: Some(body),
        timeout_ms: Some(15_000),
    };
    let resp: HttpResponse = call_json(host, services::HTTP, "request", &req).await.ok()?;
    if resp.status >= 400 {
        return None;
    }
    let parsed: OAuthTokenRes = serde_json::from_str(&resp.body).ok()?;
    if parsed.access_token.trim().is_empty() {
        return None;
    }
    let expiration_time = parsed
        .expires_in
        .map(|ttl| format_iso8601_utc(now_epoch_secs().max(0) as u64 + ttl));
    let updated = CfCredentials {
        token: parsed.access_token,
        refresh_token: parsed.refresh_token.or_else(|| creds.refresh_token.clone()),
        expiration_time: expiration_time.or_else(|| creds.expiration_time.clone()),
        account_id: creds.account_id.clone(),
        config_location: creds.config_location.clone(),
    };
    persist_refreshed_wrangler_toml(host, &updated).await;
    Some(updated)
}

async fn refresh_via_wrangler_whoami<H: Host>(
    host: &H,
    old_creds: &CfCredentials,
) -> Option<CfCredentials> {
    if !run_wrangler_whoami(host).await {
        return None;
    }
    if let Some(loc) = old_creds.config_location.as_ref()
        && let Some(fresh) = read_wrangler_config_at(host, loc, old_creds.account_id.clone()).await
        && fresh.token != old_creds.token
    {
        return Some(fresh);
    }
    let mut env = load_env_from_service(host).await;
    if !env.has_path_hints() {
        env.merge(load_env_from_shell(host).await);
    }
    let fresh = scan_wrangler_candidates(host, &env).await.into_creds()?;
    (fresh.token != old_creds.token).then_some(fresh)
}

async fn run_wrangler_whoami<H: Host>(host: &H) -> bool {
    let req = ShellRunReq {
        cwd: ".".to_owned(),
        command: provision::wrangler_shell_command("whoami", false),
        timeout_ms: Some(WHOAMI_REFRESH_TIMEOUT_MS),
        session_id: None,
        stdin: None,
    };
    let Ok(res) = call_json::<_, _, ShellRunRes>(host, services::SHELL_LOCAL, "run", &req).await
    else {
        return false;
    };
    if res.exit_code != 0 {
        return false;
    }
    let combined = format!("{}\n{}", res.stdout, res.stderr).to_ascii_lowercase();
    !combined.contains("not authenticated")
}

async fn persist_refreshed_wrangler_toml<H: Host>(host: &H, creds: &CfCredentials) {
    let Some(loc) = creds.config_location.as_ref() else {
        return;
    };
    let existing = read_config_file(host, loc).await.unwrap_or_default();
    let content = update_wrangler_toml(&existing, creds);
    let req = LocalFsWriteReq {
        root: loc.root.clone(),
        path: loc.rel_path.clone(),
        content,
    };
    let _ = call_void(host, services::FS_LOCAL, "write", &req).await;
}

pub(crate) async fn resolve_account<H: Host>(
    host: &H,
    creds: &mut CfCredentials,
) -> Result<CfAccount, HostError> {
    if let Some(id) = creds.account_id.clone() {
        let name = fetch_accounts_with_refresh(host, creds)
            .await
            .ok()
            .and_then(|list| list.into_iter().find(|a| a.id == id).map(|a| a.name))
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| "Cloudflare".to_owned());
        return Ok(CfAccount { id, name });
    }
    let accounts = fetch_accounts_with_refresh(host, creds).await?;
    let first = accounts.into_iter().next().ok_or_else(|| {
        HostError::new(
            "cloudflare_auth",
            "No Cloudflare account found for your credentials.",
        )
    })?;
    creds.account_id = Some(first.id.clone());
    Ok(first)
}

async fn fetch_accounts_with_refresh<H: Host>(
    host: &H,
    creds: &mut CfCredentials,
) -> Result<Vec<CfAccount>, HostError> {
    let resp = get_accounts(host, &creds.token).await?;
    if is_auth_rejected(&resp)
        && let Some(refreshed) = refresh_credentials(host, creds).await
    {
        *creds = refreshed;
        let retry = get_accounts(host, &creds.token).await?;
        return parse_accounts_response(&retry);
    }
    parse_accounts_response(&resp)
}

async fn get_accounts<H: Host>(host: &H, token: &str) -> Result<HttpResponse, HostError> {
    let mut headers = BTreeMap::new();
    headers.insert("authorization".to_owned(), format!("Bearer {token}"));
    let req = HttpRequest {
        method: "GET".to_owned(),
        url: format!("{}/accounts", api_base(host).await),
        headers,
        body: None,
        timeout_ms: Some(15_000),
    };
    call_json(host, services::HTTP, "request", &req).await
}

fn parse_accounts_response(resp: &HttpResponse) -> Result<Vec<CfAccount>, HostError> {
    if resp.status >= 400 {
        return Err(HostError::new(
            "cloudflare_auth",
            extract_cf_error(&resp.body)
                .unwrap_or_else(|| format!("Cloudflare accounts API returned HTTP {}.", resp.status)),
        ));
    }
    let parsed: CfAccountsResp = serde_json::from_str(&resp.body)
        .map_err(|err| HostError::new("cloudflare_decode", err.to_string()))?;
    if !parsed.success {
        return Err(HostError::new(
            "cloudflare_auth",
            extract_cf_error(&resp.body)
                .unwrap_or_else(|| "Cloudflare accounts API reported failure.".to_owned()),
        ));
    }
    Ok(parsed
        .result
        .into_iter()
        .map(|item| CfAccount {
            id: item.id,
            name: if item.name.trim().is_empty() {
                "Cloudflare".to_owned()
            } else {
                item.name
            },
        })
        .collect())
}

pub(crate) fn is_auth_rejected(resp: &HttpResponse) -> bool {
    if resp.status == 401 || resp.status == 403 {
        return true;
    }
    let Ok(val) = serde_json::from_str::<Value>(&resp.body) else {
        return false;
    };
    val.get("errors")
        .and_then(Value::as_array)
        .is_some_and(|errs| {
            errs.iter().any(|e| {
                matches!(
                    e.get("code").and_then(Value::as_u64),
                    Some(10000 | 9109 | 6003)
                )
            })
        })
}

pub(crate) fn extract_cf_error(body: &str) -> Option<String> {
    let val: Value = serde_json::from_str(body).ok()?;
    let errs = val.get("errors")?.as_array()?;
    let msg = errs.first()?.get("message")?.as_str()?.trim();
    (!msg.is_empty()).then(|| msg.to_owned())
}

fn percent_encode_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

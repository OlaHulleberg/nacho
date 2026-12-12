use std::collections::BTreeMap;

use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::services;
use serde::Deserialize;
use serde_json::Value;

use crate::host::{Host, HostError, call_json};

const DEFAULT_CF_API_BASE: &str = "https://api.cloudflare.com/client/v4";
const DEFAULT_CF_OAUTH_TOKEN_URL: &str = "https://dash.cloudflare.com/oauth2/token";
const WRANGLER_OAUTH_CLIENT_ID: &str = "54d11594-84e4-41aa-b438-e81b8fa78ee7";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CfCredentials {
    pub token: String,
    pub refresh_token: Option<String>,
    pub account_id: Option<String>,
    pub config_path: Option<String>,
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

pub(crate) fn api_base() -> String {
    env_var("NACHO_CF_API_BASE")
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| DEFAULT_CF_API_BASE.to_owned())
        .trim_end_matches('/')
        .to_owned()
}

pub(crate) fn oauth_token_url() -> String {
    env_var("NACHO_CF_OAUTH_TOKEN_URL")
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| DEFAULT_CF_OAUTH_TOKEN_URL.to_owned())
}

pub(crate) fn load_credentials() -> Option<CfCredentials> {
    if let Some(token) = env_var("CLOUDFLARE_API_TOKEN").filter(|v| !v.is_empty()) {
        return Some(CfCredentials {
            token,
            refresh_token: None,
            account_id: env_var("CLOUDFLARE_ACCOUNT_ID").filter(|v| !v.is_empty()),
            config_path: None,
        });
    }
    load_wrangler_credentials()
}

#[cfg(feature = "native")]
pub(crate) fn parse_wrangler_toml(content: &str) -> Option<CfCredentials> {
    let token = extract_toml_string(content, "oauth_token")?;
    let refresh_token = extract_toml_string(content, "refresh_token");
    Some(CfCredentials {
        token,
        refresh_token,
        account_id: env_var("CLOUDFLARE_ACCOUNT_ID").filter(|v| !v.is_empty()),
        config_path: None,
    })
}

#[cfg(feature = "native")]
pub(crate) fn extract_toml_string(content: &str, key: &str) -> Option<String> {
    for raw_line in content.lines() {
        let line = raw_line.trim();
        let Some((lhs, rhs)) = line.split_once('=') else {
            continue;
        };
        if lhs.trim() != key {
            continue;
        }
        let val = rhs.trim();
        let unquoted = val
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .or_else(|| val.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
            .unwrap_or(val)
            .trim();
        if !unquoted.is_empty() {
            return Some(unquoted.to_owned());
        }
    }
    None
}

pub(crate) async fn refresh_credentials<H: Host>(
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
        url: oauth_token_url(),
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
    let updated = CfCredentials {
        token: parsed.access_token,
        refresh_token: parsed.refresh_token.or_else(|| creds.refresh_token.clone()),
        account_id: creds.account_id.clone(),
        config_path: creds.config_path.clone(),
    };
    persist_refreshed_wrangler_toml(&updated);
    Some(updated)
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
        url: format!("{}/accounts", api_base()),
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

#[cfg(feature = "native")]
fn env_var(name: &str) -> Option<String> {
    std::env::var(name).ok().map(|v| v.trim().to_owned())
}

#[cfg(not(feature = "native"))]
fn env_var(_name: &str) -> Option<String> {
    None
}

#[cfg(feature = "native")]
fn load_wrangler_credentials() -> Option<CfCredentials> {
    for path in wrangler_config_candidates() {
        let Ok(content) = std::fs::read_to_string(&path) else {
            continue;
        };
        if let Some(mut creds) = parse_wrangler_toml(&content) {
            creds.config_path = Some(path.to_string_lossy().into_owned());
            return Some(creds);
        }
    }
    None
}

#[cfg(not(feature = "native"))]
fn load_wrangler_credentials() -> Option<CfCredentials> {
    None
}

#[cfg(feature = "native")]
fn wrangler_config_candidates() -> Vec<std::path::PathBuf> {
    use std::path::PathBuf;
    let mut paths = Vec::new();
    if let Some(custom) = env_var("NACHO_WRANGLER_CONFIG_PATH").filter(|v| !v.is_empty()) {
        paths.push(PathBuf::from(custom));
    }
    if let Some(wrangler_home) = env_var("WRANGLER_HOME").filter(|v| !v.is_empty()) {
        paths.push(PathBuf::from(wrangler_home).join("config").join("default.toml"));
    }
    if let Some(xdg) = env_var("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        paths.push(PathBuf::from(xdg).join(".wrangler").join("config").join("default.toml"));
    }
    if let Some(home) = env_var("HOME").filter(|v| !v.is_empty()) {
        let base = PathBuf::from(home);
        paths.push(base.join(".config").join(".wrangler").join("config").join("default.toml"));
        paths.push(
            base.join("Library")
                .join("Preferences")
                .join(".wrangler")
                .join("config")
                .join("default.toml"),
        );
    }
    if let Some(appdata) = env_var("APPDATA").filter(|v| !v.is_empty()) {
        paths.push(
            PathBuf::from(appdata)
                .join("xdg.config")
                .join(".wrangler")
                .join("config")
                .join("default.toml"),
        );
    }
    paths
}

#[cfg(feature = "native")]
fn persist_refreshed_wrangler_toml(creds: &CfCredentials) {
    let Some(path) = creds.config_path.as_deref() else {
        return;
    };
    let Ok(existing) = std::fs::read_to_string(path) else {
        return;
    };
    let mut lines: Vec<String> = existing
        .lines()
        .map(|line| replace_toml_value(line, creds))
        .collect();
    if !lines.iter().any(|l| l.trim_start().starts_with("oauth_token")) {
        lines.push(format!("oauth_token = \"{}\"", creds.token));
    }
    let _ = std::fs::write(path, format!("{}\n", lines.join("\n")));
}

#[cfg(not(feature = "native"))]
fn persist_refreshed_wrangler_toml(_creds: &CfCredentials) {}

#[cfg(feature = "native")]
fn replace_toml_value(line: &str, creds: &CfCredentials) -> String {
    let trimmed = line.trim();
    if let Some((lhs, _)) = trimmed.split_once('=') {
        let key = lhs.trim();
        if key == "oauth_token" {
            return format!("oauth_token = \"{}\"", creds.token);
        }
        if key == "refresh_token"
            && let Some(rt) = creds.refresh_token.as_deref()
        {
            return format!("refresh_token = \"{rt}\"");
        }
    }
    line.to_owned()
}

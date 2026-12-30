#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
use std::collections::BTreeMap;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use nacho_contracts::github::{
    GithubAuthMode, GithubAuthorityApiReq, GithubAuthorityApiRes,
    GithubAuthorityDeleteRepoPolicyReq, GithubAuthoritySetCoauthorReq,
    GithubAuthoritySetGitIdentityReq, GithubAuthoritySetPolicyReq, GithubAuthoritySetRepoPolicyReq,
    GithubCloudAccountView, GithubCloudEffectivePolicy, GithubCloudRepoPolicy,
    GithubCloudWritePolicy, GithubRuntimeAuthRes,
};

use nacho_github::policy_rules::{effective_cloud_policy,validate_github_repo_policy};
use crate::http_body::{
    accept_wants_binary, header_value, is_binary_content_type, is_json_content_type,
};
use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::{services, topics};
use serde::Deserialize;
use serde_json::{Value, json};

use super::db::{
    AccountRow, AuthorityError, CoauthorUpdate, ConnectRecord, Db, DeleteRepoPolicy,
    DeviceFlowRecord, IdentityUpdate, PolicyUpdate, RefreshRecord, Result,
};
use super::device;
use super::host::{AuthorityHost, HostError};

const API_BASE: &str = "https://api.github.com";
const USER_AGENT: &str = "nacho-cloud-github/0.1";
const ACCEPT_HEADER: &str = "application/vnd.github+json";
const API_VERSION: &str = "2022-11-28";
const MAX_TOKEN_LEN: usize = 4096;
const MAX_BODY_BYTES: usize = 1_048_576;
const MAX_WARNING_CHARS: usize = 240;
const INSTALL_WARNING: &str = "Install Nacho on GitHub to grant repository access.";
const REFRESH_WINDOW_MS: u64 = 300_000;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConnectPayload {
    token: String,
    #[serde(default)]
    auth_mode: Option<GithubAuthMode>,
    #[serde(default)]
    app_id: Option<String>,
    #[serde(default)]
    installation_id: Option<String>,
    #[serde(default)]
    expected_generation: Option<u64>,
    #[serde(default)]
    expected_policy_revision: Option<u64>,
    #[serde(default)]
    api_base: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct StatePayload {
    #[serde(default)]
    expected_generation: Option<u64>,
    #[serde(default)]
    expected_policy_revision: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct SetPolicyPayload {
    policy: GithubCloudWritePolicy,
    #[serde(default)]
    expected_generation: Option<u64>,
    #[serde(default)]
    expected_policy_revision: Option<u64>,
    #[serde(default)]
    repo_policies: Option<Vec<GithubCloudRepoPolicy>>,
}

#[derive(Debug, Clone)]
struct ValidatedCredential {
    auth_mode: GithubAuthMode,
    identity: String,
    identity_id: Option<u64>,
    identity_name: Option<String>,
    identity_email: Option<String>,
    app_id: Option<String>,
    installation_id: Option<String>,
}

struct LoginUser {
    login: String,
    id: Option<u64>,
    name: Option<String>,
    email: Option<String>,
}

pub(crate) struct UpstreamAuth {
    pub authorization: Option<String>,
    pub anonymous: bool,
    pub credential_generation: u64,
    pub policy_revision: u64,
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub(crate) struct RepoIdentity {
    pub id: u64,
    pub full_name: String,
}

pub(super) fn now_ms() -> i64 {
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        js_sys::Date::now().max(0.0) as i64
    }
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .and_then(|duration| i64::try_from(duration.as_millis()).ok())
            .unwrap_or_default()
    }
}

fn sanitize_warning(message: &str) -> String {
    let flattened: String = message
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    let trimmed = flattened.trim();
    if trimmed.chars().count() <= MAX_WARNING_CHARS {
        return trimmed.to_owned();
    }
    trimmed.chars().take(MAX_WARNING_CHARS).collect()
}

fn host_failure(error: HostError) -> AuthorityError {
    AuthorityError::new(
        502,
        "github_authority_unavailable",
        sanitize_warning(&error.message),
    )
}

fn invalid(message: impl Into<String>) -> AuthorityError {
    AuthorityError::new(400, "invalid_request", message)
}

fn required_expected(generation: Option<u64>, revision: Option<u64>) -> Result<(u64, u64)> {
    match (generation, revision) {
        (Some(generation), Some(revision)) => Ok((generation, revision)),
        _ => Err(invalid(
            "expected_generation and expected_policy_revision are required.",
        )),
    }
}

fn check_expected(row: &AccountRow, generation: Option<u64>, revision: Option<u64>) -> Result<()> {
    let mismatch_generation = generation.is_some_and(|value| value != row.credential_generation);
    let mismatch_revision = revision.is_some_and(|value| value != row.policy_revision);
    if mismatch_generation || mismatch_revision {
        return Err(AuthorityError::new(
            409,
            "conflict",
            "GitHub settings changed. Refresh and try again.",
        ));
    }
    Ok(())
}

fn valid_token(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= MAX_TOKEN_LEN
        && token
            .chars()
            .all(|ch| !ch.is_control() && !ch.is_whitespace())
}

fn clean_optional(value: Option<String>) -> Option<String> {
    value
        .map(|item| item.trim().to_owned())
        .filter(|item| !item.is_empty())
}

fn valid_numeric_id(value: &str) -> bool {
    !value.is_empty() && value.len() <= 20 && value.bytes().all(|byte| byte.is_ascii_digit())
}

fn valid_identity(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
}

fn normalize_accept(raw: Option<&str>) -> Result<String> {
    let accept = raw
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(ACCEPT_HEADER);
    if accept.len() > 1024 || accept.chars().any(char::is_control) {
        return Err(invalid("Invalid GitHub Accept header."));
    }
    Ok(accept.to_owned())
}

fn request_headers(token: Option<&str>, has_body: bool, accept: &str) -> BTreeMap<String, String> {
    let mut headers = BTreeMap::new();
    if let Some(token) = token {
        headers.insert("authorization".to_owned(), format!("Bearer {token}"));
    }
    headers.insert("accept".to_owned(), accept.to_owned());
    headers.insert("x-github-api-version".to_owned(), API_VERSION.to_owned());
    headers.insert("user-agent".to_owned(), USER_AGENT.to_owned());
    if has_body {
        headers.insert("content-type".to_owned(), "application/json".to_owned());
    }
    headers
}

fn serialize_body(body: Option<&Value>) -> Result<Option<String>> {
    let serialized = body
        .map(serde_json::to_string)
        .transpose()
        .map_err(|_| invalid("Invalid GitHub API request body."))?;
    if serialized
        .as_ref()
        .is_some_and(|text| text.len() > MAX_BODY_BYTES)
    {
        return Err(AuthorityError::new(
            413,
            "payload_too_large",
            "GitHub API request body exceeds the limit.",
        ));
    }
    Ok(serialized)
}

struct GitHubApiCall<'a> {
    method: &'a str,
    relative_path: &'a str,
    token: Option<&'a str>,
    body: Option<String>,
    accept: &'a str,
}

struct GitHubCallResult {
    response: HttpResponse,
    followed_redirect: bool,
}

async fn send_github_request<H: AuthorityHost>(host: &H, req: HttpRequest) -> Result<HttpResponse> {
    let value = host
        .call(
            services::HTTP,
            "request_no_redirect",
            serde_json::to_value(&req).map_err(|_| invalid("Invalid HTTP request."))?,
        )
        .await
        .map_err(host_failure)?;
    serde_json::from_value(value)
        .map_err(|_| host_failure(HostError::new("http", "Invalid HTTP response.")))
}

impl GitHubApiCall<'_> {
    fn into_request(self) -> HttpRequest {
        HttpRequest {
            method: self.method.to_owned(),
            url: format!("{API_BASE}{}", self.relative_path),
            headers: request_headers(self.token, self.body.is_some(), self.accept),
            body: self.body,
            timeout_ms: Some(15_000),
        }
    }
}

fn redirect_rejected() -> AuthorityError {
    AuthorityError::new(
        502,
        "github_redirect_rejected",
        "GitHub API redirect was rejected.",
    )
}

fn reject_redirect(response: HttpResponse) -> Result<HttpResponse> {
    if (300..400).contains(&response.status) {
        return Err(redirect_rejected());
    }
    Ok(response)
}

async fn github_call<H: AuthorityHost>(
    host: &H,
    method: &str,
    relative_path: &str,
    token: Option<&str>,
    body: Option<&Value>,
) -> Result<HttpResponse> {
    let call = GitHubApiCall {
        method,
        relative_path,
        token,
        body: serialize_body(body)?,
        accept: ACCEPT_HEADER,
    };
    reject_redirect(send_github_request(host, call.into_request()).await?)
}

fn valid_asset_url(url: &str) -> bool {
    let Some((host, path)) = url
        .strip_prefix("https://")
        .and_then(|rest| rest.split_once('/'))
    else {
        return false;
    };
    let host = host.to_ascii_lowercase();
    let production = host
        .strip_prefix("productionresultssa")
        .and_then(|s| s.strip_suffix(".blob.core.windows.net"))
        .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()));
    (production
        || matches!(
            host.as_str(),
            "objects.githubusercontent.com"
                | "release-assets.githubusercontent.com"
                | "pipelines.actions.githubusercontent.com"
        ))
        && !path.is_empty()
        && !path.starts_with('?')
        && url.len() <= 8192
        && !url
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace() || matches!(ch, '\\' | '#'))
}

async fn follow_asset_redirect<H: AuthorityHost>(
    host: &H,
    response: &HttpResponse,
    accept: &str,
) -> Result<HttpResponse> {
    let location = header_value(&response.headers, "location")
        .filter(|url| valid_asset_url(url))
        .ok_or_else(redirect_rejected)?;
    let req = HttpRequest {
        method: "GET".to_owned(),
        url: location.to_owned(),
        headers: BTreeMap::from([
            ("accept".to_owned(), accept.to_owned()),
            ("user-agent".to_owned(), USER_AGENT.to_owned()),
        ]),
        body: None,
        timeout_ms: Some(15_000),
    };
    let target = reject_redirect(send_github_request(host, req).await?)?;
    if !(200..300).contains(&target.status) {
        return Err(AuthorityError::new(
            502,
            "github_asset_download_failed",
            "GitHub asset download failed.",
        ));
    }
    Ok(target)
}

async fn github_api_call<H: AuthorityHost>(
    host: &H,
    call: GitHubApiCall<'_>,
) -> Result<GitHubCallResult> {
    let GitHubApiCall { method, accept, .. } = call;
    let response = send_github_request(host, call.into_request()).await?;
    let followed_redirect = response.status == 302 && method == "GET";
    let response = if followed_redirect {
        follow_asset_redirect(host, &response, accept).await?
    } else {
        reject_redirect(response)?
    };
    Ok(GitHubCallResult {
        response,
        followed_redirect,
    })
}

fn parse_json_body(response: &HttpResponse) -> Option<Value> {
    serde_json::from_str::<Value>(&response.body).ok()
}

fn optional_text(value: &Value, key: &str, max: usize) -> Option<String> {
    let text = value.get(key)?.as_str()?.trim();
    (!text.is_empty() && text.len() <= max && !text.chars().any(|ch| ch.is_control()))
        .then(|| text.to_owned())
}

async fn token_login<H: AuthorityHost>(host: &H, token: &str) -> Result<LoginUser> {
    let response = github_call(host, "GET", "/user", Some(token), None).await?;
    if response.status != 200 {
        return Err(AuthorityError::new(
            400,
            "github_auth_invalid",
            "GitHub rejected the token. Check the token and try again.",
        ));
    }
    let value = parse_json_body(&response).unwrap_or(Value::Null);
    let login = device::login_from_user(&value).ok_or_else(|| {
        AuthorityError::new(
            400,
            "github_auth_invalid",
            "GitHub rejected the token. Check the token and try again.",
        )
    })?;
    Ok(LoginUser {
        login,
        id: value["id"].as_u64().filter(|id| *id > 0),
        name: optional_text(&value, "name", 128),
        email: optional_text(&value, "email", 254),
    })
}

async fn validate_token_credential<H: AuthorityHost>(
    host: &H,
    token: &str,
    app_id: Option<&str>,
    installation_id: Option<&str>,
) -> Result<ValidatedCredential> {
    if app_id.is_some() || installation_id.is_some() {
        return Err(invalid(
            "Token authentication cannot include app_id or installation_id.",
        ));
    }
    let user = token_login(host, token).await?;
    Ok(ValidatedCredential {
        auth_mode: GithubAuthMode::Token,
        identity: user.login,
        identity_id: user.id,
        identity_name: user.name,
        identity_email: user.email,
        app_id: None,
        installation_id: None,
    })
}

async fn validate_installation_credential<H: AuthorityHost>(
    host: &H,
    token: &str,
    app_id: Option<&str>,
    installation_id: Option<&str>,
) -> Result<ValidatedCredential> {
    let app_id = clean_optional(app_id.map(str::to_owned))
        .filter(|value| valid_numeric_id(value))
        .ok_or_else(|| invalid("GitHub App authentication requires a numeric app_id."))?;
    let installation_id = clean_optional(installation_id.map(str::to_owned))
        .filter(|value| valid_numeric_id(value))
        .ok_or_else(|| invalid("GitHub App authentication requires a numeric installation_id."))?;
    let response = github_call(
        host,
        "GET",
        "/installation/repositories?per_page=1",
        Some(token),
        None,
    )
    .await?;
    let value = parse_json_body(&response).unwrap_or(Value::Null);
    if response.status != 200 || !value.get("repositories").is_some_and(Value::is_array) {
        return Err(AuthorityError::new(
            400,
            "github_auth_invalid",
            "GitHub rejected the installation token. Check the installation and try again.",
        ));
    }
    let owner = value["repositories"]
        .as_array()
        .and_then(|items| items.first())
        .and_then(|repo| repo["owner"]["login"].as_str())
        .map(str::trim)
        .filter(|login| valid_identity(login))
        .map(str::to_owned)
        .unwrap_or_else(|| format!("app-{installation_id}"));
    Ok(ValidatedCredential {
        auth_mode: GithubAuthMode::AppInstallation,
        identity: owner,
        identity_id: None,
        identity_name: None,
        identity_email: None,
        app_id: Some(app_id),
        installation_id: Some(installation_id),
    })
}

async fn validate_credential<H: AuthorityHost>(
    host: &H,
    payload: &ConnectPayload,
) -> Result<ValidatedCredential> {
    if payload
        .api_base
        .as_deref()
        .is_some_and(|value| !value.trim().is_empty())
    {
        return Err(invalid("Custom GitHub API bases are not supported."));
    }
    let token = payload.token.trim();
    if !valid_token(token) {
        return Err(invalid("Enter a valid GitHub token."));
    }
    let mode = payload.auth_mode.unwrap_or(GithubAuthMode::Token);
    match mode {
        GithubAuthMode::GhCli => Err(invalid(
            "GitHub CLI discovery is not available for Cloud accounts.",
        )),
        GithubAuthMode::AppUser => Err(invalid("GitHub App sign-in must use Connect with GitHub.")),
        GithubAuthMode::Token => {
            validate_token_credential(
                host,
                token,
                payload.app_id.as_deref(),
                payload.installation_id.as_deref(),
            )
            .await
        }
        GithubAuthMode::AppInstallation => {
            validate_installation_credential(
                host,
                token,
                payload.app_id.as_deref(),
                payload.installation_id.as_deref(),
            )
            .await
        }
    }
}

fn auth_mode_text(mode: GithubAuthMode) -> &'static str {
    match mode {
        GithubAuthMode::Token => "token",
        GithubAuthMode::AppInstallation => "app_installation",
        GithubAuthMode::AppUser => "app_user",
        GithubAuthMode::GhCli => "token",
    }
}

async fn connect<H: AuthorityHost>(
    host: &H,
    db: &Db,
    payload: ConnectPayload,
) -> Result<GithubCloudAccountView> {
    let (expected_generation, expected_revision) = required_expected(
        payload.expected_generation,
        payload.expected_policy_revision,
    )?;
    let current = db.load()?;
    check_expected(&current, Some(expected_generation), Some(expected_revision))?;
    let credential = validate_credential(host, &payload).await?;
    let row = db.save_connected(ConnectRecord {
        token: payload.token.trim(),
        refresh_token: None,
        token_expires_at_ms: None,
        refresh_token_expires_at_ms: None,
        auth_mode: auth_mode_text(credential.auth_mode),
        identity: &credential.identity,
        identity_id: credential.identity_id,
        identity_name: credential.identity_name.as_deref(),
        identity_email: credential.identity_email.as_deref(),
        app_id: credential.app_id.as_deref(),
        installation_id: credential.installation_id.as_deref(),
        warning: None,
        expected_generation,
        expected_policy_revision: expected_revision,
        now: now_ms(),
    })?;
    Ok(row.view())
}

fn expiry_from_seconds(now: i64, seconds: Option<u64>) -> Option<u64> {
    let now = u64::try_from(now.max(0)).ok()?;
    seconds.map(|value| now.saturating_add(value.saturating_mul(1_000)))
}

fn token_needs_refresh(row: &AccountRow, now: i64) -> bool {
    let now = u64::try_from(now.max(0)).unwrap_or_default();
    row.token_expires_at_ms
        .is_some_and(|expires| expires <= now.saturating_add(REFRESH_WINDOW_MS))
}

async fn active_token<H: AuthorityHost>(host: &H, db: &Db) -> Result<String> {
    let row = db.load()?;
    if !row.connected {
        return Err(AuthorityError::new(
            401,
            "github_unconfigured",
            "GitHub is not connected in Cloud settings.",
        ));
    }
    let Some(token) = row.token.clone() else {
        return Err(AuthorityError::new(
            401,
            "github_unconfigured",
            "GitHub is not connected in Cloud settings.",
        ));
    };
    if !token_needs_refresh(&row, now_ms()) {
        return Ok(token);
    }
    let Some(refresh_token) = row.refresh_token.clone() else {
        return Ok(token);
    };
    let grant = match device::refresh(host, &refresh_token).await {
        Ok(grant) => grant,
        Err(error) => {
            if error.code == "github_auth_expired" {
                let _ = db.update_warning(Some(&error.message), now_ms());
            }
            return Err(error);
        }
    };
    let now = now_ms();
    let next_refresh = grant
        .refresh_token
        .as_deref()
        .or(Some(refresh_token.as_str()));
    let updated = db.update_refreshed_token(RefreshRecord {
        old_token: &token,
        new_token: &grant.access_token,
        refresh_token: next_refresh,
        token_expires_at_ms: expiry_from_seconds(now, grant.expires_in_secs),
        refresh_token_expires_at_ms: expiry_from_seconds(now, grant.refresh_token_expires_in_secs)
            .or(row.refresh_token_expires_at_ms),
        now,
    })?;
    if !updated.connected {
        return Err(AuthorityError::new(
            401,
            "github_unconfigured",
            "GitHub is not connected in Cloud settings.",
        ));
    }
    updated.token.ok_or_else(|| {
        AuthorityError::new(
            401,
            "github_unconfigured",
            "GitHub is not connected in Cloud settings.",
        )
    })
}

async fn has_installation<H: AuthorityHost>(host: &H, token: &str) -> Result<bool> {
    let response = github_call(
        host,
        "GET",
        "/user/installations?per_page=1",
        Some(token),
        None,
    )
    .await?;
    if response.status != 200 {
        return Err(AuthorityError::new(
            502,
            "github_installations_unavailable",
            "Could not check GitHub app installations.",
        ));
    }
    let value = parse_json_body(&response).unwrap_or(Value::Null);
    device::installation_count(&value)
        .map(|count| count > 0)
        .ok_or_else(|| {
            AuthorityError::new(
                502,
                "github_installations_unavailable",
                "GitHub returned an invalid installation list.",
            )
        })
}

async fn device_start<H: AuthorityHost>(
    host: &H,
    db: &Db,
    payload: StatePayload,
) -> Result<AccountRow> {
    let (generation, revision) = required_expected(
        payload.expected_generation,
        payload.expected_policy_revision,
    )?;
    let current = db.load()?;
    check_expected(&current, Some(generation), Some(revision))?;
    if current.connected {
        return Err(invalid("Disconnect GitHub before signing in again."));
    }
    let flow = device::start(host).await?;
    let now = now_ms();
    let expires_at_ms = u64::try_from(now.max(0))
        .unwrap_or_default()
        .saturating_add(flow.expires_in_secs.saturating_mul(1_000));
    db.save_device_flow(DeviceFlowRecord {
        device_code: &flow.device_code,
        user_code: &flow.user_code,
        verification_uri: &flow.verification_uri,
        expires_at_ms,
        interval_secs: flow.interval_secs,
        last_poll_ms: 0,
        now,
    })?;
    db.load()
}

async fn complete_device_connect<H: AuthorityHost>(
    host: &H,
    db: &Db,
    grant: device::TokenGrant,
    expected: (u64, u64),
    now: i64,
) -> Result<AccountRow> {
    let user = token_login(host, &grant.access_token).await?;
    let warning = match has_installation(host, &grant.access_token).await {
        Ok(false) => Some(INSTALL_WARNING),
        _ => None,
    };
    let row = db.save_connected(ConnectRecord {
        token: &grant.access_token,
        refresh_token: grant.refresh_token.as_deref(),
        token_expires_at_ms: expiry_from_seconds(now, grant.expires_in_secs),
        refresh_token_expires_at_ms: expiry_from_seconds(now, grant.refresh_token_expires_in_secs),
        auth_mode: "app_user",
        identity: &user.login,
        identity_id: user.id,
        identity_name: user.name.as_deref(),
        identity_email: user.email.as_deref(),
        app_id: Some(device::APP_ID),
        installation_id: None,
        warning,
        expected_generation: expected.0,
        expected_policy_revision: expected.1,
        now,
    })?;
    Ok(row)
}

async fn device_poll<H: AuthorityHost>(
    host: &H,
    db: &Db,
    payload: StatePayload,
) -> Result<AccountRow> {
    let (generation, revision) = required_expected(
        payload.expected_generation,
        payload.expected_policy_revision,
    )?;
    let current = db.load()?;
    check_expected(&current, Some(generation), Some(revision))?;
    let Some(flow) = db.load_device_flow()? else {
        return Err(invalid("No GitHub sign-in is in progress."));
    };
    let now = now_ms();
    let now_u64 = u64::try_from(now.max(0)).unwrap_or_default();
    if flow.expires_at_ms <= now_u64 {
        db.clear_device_flow()?;
        return Err(AuthorityError::new(
            400,
            "github_device_expired",
            "GitHub sign-in code expired. Start again.",
        ));
    }
    let outcome = match device::poll(host, &flow.device_code).await {
        Ok(outcome) => outcome,
        Err(error) => {
            if matches!(
                error.code,
                "github_auth_denied" | "github_device_expired" | "github_device_failed"
            ) {
                let _ = db.clear_device_flow();
            }
            return Err(error);
        }
    };
    match outcome {
        device::PollOutcome::Pending => db.load(),
        device::PollOutcome::Token(grant) => {
            complete_device_connect(host, db, grant, (generation, revision), now).await
        }
    }
}

fn device_cancel(db: &Db, payload: StatePayload) -> Result<AccountRow> {
    let (generation, revision) = required_expected(
        payload.expected_generation,
        payload.expected_policy_revision,
    )?;
    let current = db.load()?;
    check_expected(&current, Some(generation), Some(revision))?;
    db.clear_device_flow()?;
    db.load()
}

async fn check_installation<H: AuthorityHost>(
    host: &H,
    db: &Db,
    payload: StatePayload,
) -> Result<AccountRow> {
    let (generation, revision) = required_expected(
        payload.expected_generation,
        payload.expected_policy_revision,
    )?;
    let current = db.load()?;
    check_expected(&current, Some(generation), Some(revision))?;
    if !current.connected {
        return Err(AuthorityError::new(
            401,
            "github_unconfigured",
            "GitHub is not connected in Cloud settings.",
        ));
    }
    let token = active_token(host, db).await?;
    let warning = match has_installation(host, &token).await? {
        true => None,
        false => Some(INSTALL_WARNING),
    };
    db.update_warning(warning, now_ms())
}

async fn disconnect(db: &Db, payload: StatePayload) -> Result<GithubCloudAccountView> {
    let (expected_generation, expected_revision) = required_expected(
        payload.expected_generation,
        payload.expected_policy_revision,
    )?;
    let row = db.disconnect(
        expected_generation,
        expected_revision,
        Some("Cloud GitHub account disconnected."),
        now_ms(),
    )?;
    Ok(row.view())
}

async fn reset(db: &Db, payload: StatePayload) -> Result<GithubCloudAccountView> {
    let (expected_generation, expected_revision) = required_expected(
        payload.expected_generation,
        payload.expected_policy_revision,
    )?;
    let row = db.reset(expected_generation, expected_revision, now_ms())?;
    Ok(row.view())
}

fn validate_repo_policies(policies: &[GithubCloudRepoPolicy]) -> Result<()> {
    let mut seen = std::collections::BTreeSet::new();
    for policy in policies {
        validate_github_repo_policy(policy).map_err(invalid)?;
        let key = (
            policy.owner.to_ascii_lowercase(),
            policy.repo.to_ascii_lowercase(),
        );
        if !seen.insert(key) {
            return Err(invalid("Duplicate repository policy."));
        }
    }
    Ok(())
}

fn set_policy(db: &Db, payload: SetPolicyPayload) -> Result<GithubCloudAccountView> {
    let expected_revision = payload
        .expected_policy_revision
        .ok_or_else(|| invalid("expected_policy_revision is required."))?;
    if let Some(policies) = payload.repo_policies.as_deref() {
        validate_repo_policies(policies)?;
    }
    let row = db.set_policy(PolicyUpdate {
        policy: payload.policy,
        repo_policies: payload.repo_policies.as_deref(),
        expected_generation: payload.expected_generation,
        expected_policy_revision: expected_revision,
        now: now_ms(),
    })?;
    Ok(row.view())
}

pub(crate) fn set_repo_policy(
    db: &Db,
    req: GithubAuthoritySetRepoPolicyReq,
) -> Result<GithubCloudAccountView> {
    validate_github_repo_policy(&req.repo_policy).map_err(invalid)?;
    let row = db.set_repo_policy(
        req.repo_policy,
        req.expected_generation,
        req.expected_policy_revision,
        now_ms(),
    )?;
    Ok(row.view())
}

pub(crate) fn delete_repo_policy(
    db: &Db,
    req: GithubAuthorityDeleteRepoPolicyReq,
) -> Result<GithubCloudAccountView> {
    let row = db.delete_repo_policy(DeleteRepoPolicy {
        owner: &req.owner,
        repo: &req.repo,
        expected_generation: req.expected_generation,
        expected_policy_revision: req.expected_policy_revision,
        now: now_ms(),
    })?;
    Ok(row.view())
}

fn clean_identity_value(value: Option<String>, label: &str, max: usize) -> Result<Option<String>> {
    let Some(trimmed) = value
        .as_deref()
        .map(str::trim)
        .filter(|item| !item.is_empty())
    else {
        return Ok(None);
    };
    if trimmed.len() > max
        || trimmed.chars().any(|ch| ch.is_control())
        || trimmed.contains(['<', '>'])
    {
        return Err(invalid(format!("Enter a valid Git {label}.")));
    }
    Ok(Some(trimmed.to_owned()))
}

fn validate_git_email(value: Option<String>) -> Result<Option<String>> {
    let Some(email) = clean_identity_value(value, "email", 254)? else {
        return Ok(None);
    };
    let (local, domain) = email
        .split_once('@')
        .ok_or_else(|| invalid("Enter a valid Git email."))?;
    if local.is_empty()
        || domain.is_empty()
        || domain.contains('@')
        || email.chars().any(char::is_whitespace)
    {
        return Err(invalid("Enter a valid Git email."));
    }
    Ok(Some(email))
}

pub(crate) fn set_git_identity(
    db: &Db,
    req: GithubAuthoritySetGitIdentityReq,
) -> Result<GithubCloudAccountView> {
    let git_name = clean_identity_value(req.git_name, "name", 128)?;
    let git_email = validate_git_email(req.git_email)?;
    let current = db.load()?;
    if current.policy_revision != req.expected_policy_revision {
        return Err(AuthorityError::new(
            409,
            "conflict",
            "Cloud GitHub settings changed. Refresh settings and retry.",
        ));
    }
    let row = db.set_git_identity(IdentityUpdate {
        git_name: git_name.as_deref(),
        git_email: git_email.as_deref(),
        expected_generation: req.expected_generation,
        expected_git_identity_revision: req.expected_git_identity_revision,
        now: now_ms(),
    })?;
    Ok(row.view())
}

pub(crate) fn set_coauthor(
    db: &Db,
    req: GithubAuthoritySetCoauthorReq,
) -> Result<GithubCloudAccountView> {
    let row = db.set_coauthor(CoauthorUpdate {
        coauthor_commits: req.coauthor_commits,
        expected_generation: req.expected_generation,
        expected_policy_revision: req.expected_policy_revision,
        expected_git_identity_revision: req.expected_git_identity_revision,
        now: now_ms(),
    })?;
    Ok(row.view())
}

pub(crate) fn runtime_auth(db: &Db) -> Result<GithubRuntimeAuthRes> {
    let view = db.view()?;
    Ok(GithubRuntimeAuthRes {
        connected: view.connected,
        git_name: view.git_identity.name,
        git_email: view.git_identity.email,
        credential_generation: view.credential_generation,
        policy_revision: view.policy_revision,
        git_identity_revision: view.git_identity_revision,
        coauthor_commits: view.coauthor_commits,
    })
}

pub(crate) fn account_status(db: &Db) -> Result<GithubCloudAccountView> {
    db.view()
}

pub(crate) fn set_policy_req(
    db: &Db,
    req: GithubAuthoritySetPolicyReq,
) -> Result<GithubCloudAccountView> {
    set_policy(
        db,
        SetPolicyPayload {
            policy: req.policy,
            expected_generation: req.expected_generation,
            expected_policy_revision: Some(req.expected_policy_revision),
            repo_policies: req.repo_policies,
        },
    )
}

pub(crate) fn effective_policy(
    db: &Db,
    owner: &str,
    repo: &str,
) -> Result<GithubCloudEffectivePolicy> {
    let row = db.load()?;
    Ok(effective_cloud_policy(
        row.policy,
        &row.repo_policies,
        owner,
        repo,
    ))
}

fn validate_method(method: &str) -> Result<&'static str> {
    match method.trim().to_ascii_uppercase().as_str() {
        "GET" => Ok("GET"),
        "POST" => Ok("POST"),
        "PUT" => Ok("PUT"),
        "PATCH" => Ok("PATCH"),
        "DELETE" => Ok("DELETE"),
        _ => Err(invalid("Unsupported GitHub API method.")),
    }
}

fn path_segment_valid(segment: &str) -> bool {
    let lower = segment.to_ascii_lowercase();
    lower.split("%2f").all(|s| !matches!(s, "" | "." | ".."))
        && !segment.contains('@')
        && !segment.contains("://")
        && !segment.contains(['\\', '#', '\0'])
        && !["%2e", "%5c", "%00"]
            .iter()
            .any(|needle| lower.contains(needle))
}

fn validate_relative_path(path: &str) -> Result<()> {
    if path.is_empty()
        || path.len() > 2048
        || !path.starts_with('/')
        || path.contains("//")
        || path.contains(['\\', '#', '\0'])
        || path.chars().any(|ch| ch.is_control() || ch.is_whitespace())
        || path.contains("://")
    {
        return Err(invalid("Invalid GitHub API path."));
    }
    let (path_part, query_part) = match path.split_once('?') {
        Some((path_part, query_part)) => (path_part, Some(query_part)),
        None => (path, None),
    };
    if path_part != "/"
        && path_part
            .strip_suffix('/')
            .unwrap_or(path_part)
            .split('/')
            .skip(1)
            .enumerate()
            .any(|(idx, segment)| {
                !path_segment_valid(segment)
                    || (segment.to_ascii_lowercase().contains("%2f")
                        && (idx < 3 || !path_part.starts_with("/repos/")))
            })
    {
        return Err(invalid("Invalid GitHub API path."));
    }
    if let Some(query) = query_part
        && (query.is_empty() || query.len() > 512 || query.contains('?'))
    {
        return Err(invalid("Invalid GitHub API query."));
    }
    Ok(())
}

fn build_api_response(
    result: GitHubCallResult,
    binary_requested: bool,
) -> Result<GithubAuthorityApiRes> {
    let GitHubCallResult {
        response,
        followed_redirect,
    } = result;
    let binary_success = binary_requested && (200..300).contains(&response.status);
    if binary_success && !followed_redirect && is_json_content_type(&response.headers) {
        return Err(AuthorityError::new(
            502,
            "github_binary_not_negotiated",
            "GitHub API returned JSON metadata instead of the requested binary asset.",
        ));
    }
    let (body, body_base64) = if binary_success || is_binary_content_type(&response.headers) {
        (None, Some(response.body))
    } else {
        ((!response.body.is_empty()).then_some(response.body), None)
    };
    Ok(GithubAuthorityApiRes {
        status: response.status,
        headers: Db::filtered_api_headers(&response.headers),
        body,
        body_base64,
    })
}

pub(crate) async fn api_request<H: AuthorityHost>(
    host: &H,
    db: &Db,
    req: GithubAuthorityApiReq,
) -> Result<GithubAuthorityApiRes> {
    authorize_api(host, &req).await?;
    authorized_request(host, db, req).await
}

pub(super) async fn authorized_request<H: AuthorityHost>(
    host: &H,
    db: &Db,
    req: GithubAuthorityApiReq,
) -> Result<GithubAuthorityApiRes> {
    required_expected(req.expected_generation, req.expected_policy_revision)?;
    let method = validate_method(&req.method)?;
    validate_relative_path(&req.relative_path)?;
    let accept = normalize_accept(req.accept.as_deref())?;
    let body = serialize_body(req.body.as_ref())?;
    let row = db.load()?;
    check_expected(&row, req.expected_generation, req.expected_policy_revision)?;
    if crate::git_cf::gh_policy::graphql_path(&req.relative_path)
        && crate::git_cf::gh_policy::gh_graphql_is_mutation(req.body.as_ref())
        && (host.zone() != nacho_contracts::permissions::ROOT_ZONE_ID
            || row.policy != GithubCloudWritePolicy::FullAccess)
    {
        return Err(AuthorityError::new(
            403,
            "github_read_only",
            "GraphQL mutation denied",
        ));
    }
    let token = active_token(host, db).await?;
    let call = GitHubApiCall {
        method,
        relative_path: &req.relative_path,
        token: Some(&token),
        body,
        accept: &accept,
    };
    build_api_response(
        github_api_call(host, call).await?,
        accept_wants_binary(&accept),
    )
}

pub(crate) async fn upstream_auth<H: AuthorityHost>(
    host: &H,
    db: &Db,
    expected_generation: Option<u64>,
    expected_policy_revision: Option<u64>,
    repo: Option<(&str, &str)>,
) -> Result<UpstreamAuth> {
    authorize(host, repo, false).await?;
    let row = db.load()?;
    check_expected(&row, expected_generation, expected_policy_revision)?;
    if !row.connected {
        return Ok(UpstreamAuth {
            authorization: None,
            anonymous: true,
            credential_generation: row.credential_generation,
            policy_revision: row.policy_revision,
        });
    }
    let token = active_token(host, db).await?;
    let pair = STANDARD.encode(format!("x-access-token:{token}"));
    Ok(UpstreamAuth {
        authorization: Some(format!("Basic {pair}")),
        anonymous: false,
        credential_generation: row.credential_generation,
        policy_revision: row.policy_revision,
    })
}

pub(crate) async fn repo_identity<H: AuthorityHost>(
    host: &H,
    db: &Db,
    owner: &str,
    repo: &str,
) -> Result<Option<RepoIdentity>> {
    let row = db.load()?;
    if !row.connected {
        return Ok(None);
    }
    let token = active_token(host, db).await?;
    let path = format!("/repos/{}/{}", percent_encode(owner), percent_encode(repo));
    let response = github_call(host, "GET", &path, Some(&token), None).await?;
    if response.status == 404 {
        return Err(AuthorityError::new(
            404,
            "github_repo_not_found",
            "Repository was not found or is not accessible.",
        ));
    }
    let value = parse_json_body(&response).unwrap_or(Value::Null);
    let id = value.get("id").and_then(Value::as_u64).ok_or_else(|| {
        AuthorityError::new(
            502,
            "github_repo_invalid",
            "GitHub returned an invalid repository.",
        )
    })?;
    let full_name = value
        .get("full_name")
        .and_then(Value::as_str)
        .filter(|name| !name.trim().is_empty())
        .map(str::to_owned)
        .ok_or_else(|| {
            AuthorityError::new(
                502,
                "github_repo_invalid",
                "GitHub returned an invalid repository.",
            )
        })?;
    Ok(Some(RepoIdentity { id, full_name }))
}

fn percent_encode(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn parse_settings_payload(input: Value) -> Result<(String, Value)> {
    let Some(object) = input.as_object() else {
        return Err(invalid("Invalid settings payload."));
    };
    if let Some(integration) = object.get("integration")
        && integration.as_str() != Some("github")
    {
        return Err(invalid("Unsupported integration."));
    }
    let action = object
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("status")
        .trim()
        .to_ascii_lowercase()
        .replace('_', "-");
    let payload = match object.get("payload") {
        Some(value) if !value.is_null() => value.clone(),
        _ => {
            let mut rest = object.clone();
            rest.remove("integration");
            rest.remove("action");
            rest.remove("payload");
            Value::Object(rest)
        }
    };
    Ok((action, payload))
}

fn parse_json<T: for<'de> Deserialize<'de>>(payload: Value) -> Result<T> {
    serde_json::from_value(payload).map_err(|_| {
        AuthorityError::new(400, "invalid_request", "Invalid GitHub settings payload.")
    })
}

async fn emit_invalidation<H: AuthorityHost>(host: &H) {
    let payload = json!({ "kind": "github_cloud_account" });
    let _ = host.emit(topics::GITHUB_UPDATED, payload.clone()).await;
    let _ = host.emit(topics::UI_UPDATED, payload).await;
}

pub(crate) async fn settings_get(db: &Db) -> Result<GithubCloudAccountView> {
    db.view()
}

pub(crate) async fn settings_post<H: AuthorityHost>(
    host: &H,
    db: &Db,
    input: Value,
) -> Result<GithubCloudAccountView> {
    let (action, payload) = parse_settings_payload(input)?;
    settings_action(host, db, &action, payload).await
}

async fn settings_action<H: AuthorityHost>(
    host: &H,
    db: &Db,
    action: &str,
    payload: Value,
) -> Result<GithubCloudAccountView> {
    let view = match action {
        "status" | "get" => db.view()?,
        "connect" => connect(host, db, parse_json(payload)?).await?,
        "device-start" => device_start(host, db, parse_json(payload)?).await?.view(),
        "device-poll" => device_poll(host, db, parse_json(payload)?).await?.view(),
        "device-cancel" => device_cancel(db, parse_json(payload)?)?.view(),
        "check-installation" => check_installation(host, db, parse_json(payload)?)
            .await?
            .view(),
        "disconnect" => disconnect(db, parse_json(payload)?).await?,
        "reset" => reset(db, parse_json(payload)?).await?,
        "set-policy" => set_policy(db, parse_json(payload)?)?,
        "set-repo-policy" => set_repo_policy(db, parse_json(payload)?)?,
        "delete-repo-policy" => delete_repo_policy(db, parse_json(payload)?)?,
        "set-git-identity" => set_git_identity(db, parse_json(payload)?)?,
        "set-coauthor" => set_coauthor(db, parse_json(payload)?)?,
        _ => return Err(invalid("Unsupported GitHub settings action.")),
    };
    if action != "status" && action != "get" {
        emit_invalidation(host).await;
    }
    Ok(view)
}

pub(crate) async fn settings_request<H: AuthorityHost>(
    host: &H,
    db: &Db,
    input: Value,
) -> Result<(Value, bool)> {
    let (action, payload) = parse_settings_payload(input)?;
    if action == "api-request" {
        let req: GithubAuthorityApiReq = parse_json(payload)?;
        let response = api_request(host, db, req).await?;
        return Ok((json!(response), false));
    }
    let view = settings_action(host, db, &action, payload).await?;
    Ok((json!(view), !matches!(action.as_str(), "status" | "get")))
}

pub(super) async fn authorize(
    host: &impl AuthorityHost,
    repo: Option<(&str, &str)>,
    write: bool,
) -> Result<nacho_contracts::permissions::Grants> {
    let denied = || AuthorityError::new(403, "github_disabled", "GitHub is disabled");
    if !nacho_contracts::permissions::valid_zone_id(host.zone()) {
        return Err(denied());
    }
    let response = host
        .call(
            services::PERMISSIONS,
            "effective_grants",
            json!({"zone_id":host.zone()}),
        )
        .await
        .map_err(|_| denied())?;
    let grants: nacho_contracts::permissions::EffectiveGrantsRes =
        serde_json::from_value(response).map_err(|_| denied())?;
    nacho_github::policy_rules::require_access(&grants.grants, repo, write)
        .map_err(|code| AuthorityError::new(403, code, code))?;
    Ok(grants.grants)
}

async fn authorize_api(host: &impl AuthorityHost, req: &GithubAuthorityApiReq) -> Result<()> {
    use crate::git_cf::gh_policy::{api_write, gh_path_valid, gh_repo_from_path};
    if !gh_path_valid(&req.relative_path) {
        return Err(AuthorityError::new(
            403,
            "github_path_not_allowed",
            "Invalid path",
        ));
    }
    let repo = gh_repo_from_path(&req.relative_path);
    let write = api_write(&req.method, &req.relative_path, req.body.as_ref());
    authorize(
        host,
        repo.as_ref().map(|(o, r)| (o.as_str(), r.as_str())),
        write,
    )
    .await?;
    Ok(())
}

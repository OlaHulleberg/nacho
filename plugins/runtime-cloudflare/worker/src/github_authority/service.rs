#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
use std::collections::BTreeMap;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use nacho_contracts::github::{
    GithubAuthMode, GithubAuthorityApiReq, GithubAuthorityApiRes,
    GithubAuthorityDeleteRepoPolicyReq, GithubAuthoritySetPolicyReq,
    GithubAuthoritySetRepoPolicyReq, GithubCloudAccountView, GithubCloudEffectivePolicy,
    GithubCloudWritePolicy, GithubCloudRepoPolicy,
};

use crate::github_policy::{effective_cloud_policy, validate_github_repo_policy};
use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::{services, topics};
use serde::Deserialize;
use serde_json::{Value, json};

use super::db::{
    AccountRow, AuthorityError, ConnectRecord, Db, DeleteRepoPolicy, PolicyUpdate, Result,
};
use super::host::{AuthorityHost, HostError};

const API_BASE: &str = "https://api.github.com";
const USER_AGENT: &str = "nacho-cloud-github/0.1";
const ACCEPT_HEADER: &str = "application/vnd.github+json";
const API_VERSION: &str = "2022-11-28";
const MAX_TOKEN_LEN: usize = 4096;
const MAX_BODY_BYTES: usize = 1_048_576;
const MAX_WARNING_CHARS: usize = 240;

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
    app_id: Option<String>,
    installation_id: Option<String>,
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

fn now_ms() -> i64 {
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
        && token.chars().all(|ch| !ch.is_control() && !ch.is_whitespace())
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

fn request_headers(token: Option<&str>, has_body: bool) -> BTreeMap<String, String> {
    let mut headers = BTreeMap::new();
    if let Some(token) = token {
        headers.insert("authorization".to_owned(), format!("Bearer {token}"));
    }
    headers.insert("accept".to_owned(), ACCEPT_HEADER.to_owned());
    headers.insert("x-github-api-version".to_owned(), API_VERSION.to_owned());
    headers.insert("user-agent".to_owned(), USER_AGENT.to_owned());
    if has_body {
        headers.insert("content-type".to_owned(), "application/json".to_owned());
    }
    headers
}

async fn github_call<H: AuthorityHost>(
    host: &H,
    method: &str,
    relative_path: &str,
    token: Option<&str>,
    body: Option<&Value>,
) -> Result<HttpResponse> {
    let serialized = match body {
        Some(value) => Some(
            serde_json::to_string(value)
                .map_err(|_| invalid("Invalid GitHub API request body."))?,
        ),
        None => None,
    };
    if serialized.as_ref().is_some_and(|text| text.len() > MAX_BODY_BYTES) {
        return Err(AuthorityError::new(
            413,
            "payload_too_large",
            "GitHub API request body exceeds the limit.",
        ));
    }
    let req = HttpRequest {
        method: method.to_owned(),
        url: format!("{API_BASE}{relative_path}"),
        headers: request_headers(token, serialized.is_some()),
        body: serialized,
        timeout_ms: Some(15_000),
    };
    let value = host
        .call(
            services::HTTP,
            "request_no_redirect",
            serde_json::to_value(&req).map_err(|_| invalid("Invalid HTTP request."))?,
        )
        .await
        .map_err(host_failure)?;
    let response: HttpResponse =
        serde_json::from_value(value).map_err(|_| host_failure(HostError::new("http", "Invalid HTTP response.")))?;
    if (300..400).contains(&response.status) {
        return Err(AuthorityError::new(
            502,
            "github_redirect_rejected",
            "GitHub API redirect was rejected.",
        ));
    }
    Ok(response)
}

fn parse_json_body(response: &HttpResponse) -> Option<Value> {
    serde_json::from_str::<Value>(&response.body).ok()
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
    let response = github_call(host, "GET", "/user", Some(token), None).await?;
    let value = parse_json_body(&response).unwrap_or(Value::Null);
    let login = value
        .get("login")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|login| valid_identity(login));
    if response.status != 200 || login.is_none() {
        return Err(AuthorityError::new(
            400,
            "github_auth_invalid",
            "GitHub rejected the token. Check the token and try again.",
        ));
    }
    Ok(ValidatedCredential {
        auth_mode: GithubAuthMode::Token,
        identity: login.unwrap_or_default().to_owned(),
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
        .ok_or_else(|| {
            invalid("GitHub App authentication requires a numeric installation_id.")
        })?;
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
        GithubAuthMode::GhCli => "token",
    }
}

async fn connect<H: AuthorityHost>(
    host: &H,
    db: &Db,
    payload: ConnectPayload,
) -> Result<GithubCloudAccountView> {
    let (expected_generation, expected_revision) =
        required_expected(payload.expected_generation, payload.expected_policy_revision)?;
    let current = db.load()?;
    check_expected(&current, Some(expected_generation), Some(expected_revision))?;
    let credential = validate_credential(host, &payload).await?;
    let row = db.save_connected(ConnectRecord {
        token: payload.token.trim(),
        auth_mode: auth_mode_text(credential.auth_mode),
        identity: &credential.identity,
        app_id: credential.app_id.as_deref(),
        installation_id: credential.installation_id.as_deref(),
        expected_generation,
        expected_policy_revision: expected_revision,
        now: now_ms(),
    })?;
    Ok(row.view())
}

async fn disconnect(db: &Db, payload: StatePayload) -> Result<GithubCloudAccountView> {
    let (expected_generation, expected_revision) =
        required_expected(payload.expected_generation, payload.expected_policy_revision)?;
    let row = db.disconnect(
        expected_generation,
        expected_revision,
        Some("Cloud GitHub account disconnected."),
        now_ms(),
    )?;
    Ok(row.view())
}

async fn reset(db: &Db, payload: StatePayload) -> Result<GithubCloudAccountView> {
    let (expected_generation, expected_revision) =
        required_expected(payload.expected_generation, payload.expected_policy_revision)?;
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

fn set_policy(
    db: &Db,
    payload: SetPolicyPayload,
) -> Result<GithubCloudAccountView> {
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

pub(crate) fn set_repo_policy(db: &Db, req: GithubAuthoritySetRepoPolicyReq) -> Result<GithubCloudAccountView> {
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

pub(crate) fn account_status(db: &Db) -> Result<GithubCloudAccountView> {
    db.view()
}

pub(crate) fn set_policy_req(db: &Db, req: GithubAuthoritySetPolicyReq) -> Result<GithubCloudAccountView> {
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
    !segment.is_empty()
        && segment != "."
        && segment != ".."
        && !segment.contains('@')
        && !segment.contains("://")
        && !segment.contains(['\\', '#', '\0'])
        && !["%2e", "%2f", "%5c", "%00"].iter().any(|needle| lower.contains(needle))
}

fn validate_relative_path(path: &str) -> Result<()> {
    if path.is_empty()
        || path.len() > 2048
        || !path.starts_with('/')
        || path.starts_with("//")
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
    if path_part
        .split('/')
        .skip(1)
        .any(|segment| !path_segment_valid(segment))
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

fn validate_body(body: Option<&Value>) -> Result<()> {
    if let Some(value) = body {
        let size = serde_json::to_vec(value)
            .map(|bytes| bytes.len())
            .map_err(|_| invalid("Invalid GitHub API request body."))?;
        if size > MAX_BODY_BYTES {
            return Err(AuthorityError::new(
                413,
                "payload_too_large",
                "GitHub API request body exceeds the limit.",
            ));
        }
    }
    Ok(())
}

pub(crate) async fn api_request<H: AuthorityHost>(
    host: &H,
    db: &Db,
    req: GithubAuthorityApiReq,
) -> Result<GithubAuthorityApiRes> {
    required_expected(req.expected_generation, req.expected_policy_revision)?;
    let method = validate_method(&req.method)?;
    validate_relative_path(&req.relative_path)?;
    validate_body(req.body.as_ref())?;
    let row = db.load()?;
    if !row.connected || row.token.is_none() {
        return Err(AuthorityError::new(
            401,
            "github_unconfigured",
            "GitHub is not connected in Cloud settings.",
        ));
    }
    check_expected(&row, req.expected_generation, req.expected_policy_revision)?;
    let response = github_call(
        host,
        method,
        &req.relative_path,
        row.token.as_deref(),
        req.body.as_ref(),
    )
    .await?;
    Ok(GithubAuthorityApiRes {
        status: response.status,
        headers: Db::filtered_api_headers(&response.headers),
        body: (!response.body.is_empty()).then_some(response.body),
    })
}

pub(crate) async fn upstream_auth(
    db: &Db,
    expected_generation: Option<u64>,
    expected_policy_revision: Option<u64>,
) -> Result<UpstreamAuth> {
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
    let token = row.token.ok_or_else(|| {
        AuthorityError::new(
            500,
            "github_account_invalid",
            "Cloud GitHub credential is unavailable.",
        )
    })?;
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
    let path = format!(
        "/repos/{}/{}",
        percent_encode(owner),
        percent_encode(repo)
    );
    let response = github_call(host, "GET", &path, row.token.as_deref(), None).await?;
    if response.status == 404 {
        return Err(AuthorityError::new(
            404,
            "github_repo_not_found",
            "Repository was not found or is not accessible.",
        ));
    }
    let value = parse_json_body(&response).unwrap_or(Value::Null);
    let id = value
        .get("id")
        .and_then(Value::as_u64)
        .ok_or_else(|| AuthorityError::new(502, "github_repo_invalid", "GitHub returned an invalid repository."))?;
    let full_name = value
        .get("full_name")
        .and_then(Value::as_str)
        .filter(|name| !name.trim().is_empty())
        .map(str::to_owned)
        .ok_or_else(|| AuthorityError::new(502, "github_repo_invalid", "GitHub returned an invalid repository."))?;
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
        "disconnect" => disconnect(db, parse_json(payload)?).await?,
        "reset" => reset(db, parse_json(payload)?).await?,
        "set-policy" => set_policy(db, parse_json(payload)?)?,
        "set-repo-policy" => set_repo_policy(db, parse_json(payload)?)?,
        "delete-repo-policy" => delete_repo_policy(db, parse_json(payload)?)?,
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

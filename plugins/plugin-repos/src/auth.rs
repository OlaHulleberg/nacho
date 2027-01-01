use std::collections::BTreeMap;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use nacho_contracts::accounts::{AccountCredentialReq, AccountCredentialRes, ListAccountsRes};
use nacho_contracts::browser_auth::{
    AwaitLoopbackReq, AwaitLoopbackRes, OpenUrlReq, StartLoopbackReq, StartLoopbackRes,
};
use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::services;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::host::{Host, HostError, call_json};
use crate::model::{
    PendingDeviceAuth, RepoAuthConfig, RepoAuthMethod, RepoAuthScope, RepoAuthState, RepoSource,
    StoredAuthToken,
};
use crate::store;

const USER_AGENT: &str = "nacho-plugin-repos/0.1.0";
const LOOPBACK_TIMEOUT_MS: u64 = 180_000;

#[derive(Debug, Default, Deserialize)]
struct ProtectedResourceMeta {
    #[serde(default)]
    authorization_servers: Vec<String>,
    #[serde(default)]
    scopes_supported: Vec<String>,
    #[serde(default)]
    methods: Vec<RepoAuthMethod>,
    #[serde(default)]
    allowed_hosts: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
struct AuthServerMeta {
    #[serde(default)]
    authorization_endpoint: String,
    #[serde(default)]
    token_endpoint: String,
    #[serde(default)]
    device_authorization_endpoint: Option<String>,
    #[serde(default)]
    registration_endpoint: Option<String>,
}

#[derive(Debug, Deserialize)]
struct DeviceAuthResp {
    device_code: String,
    user_code: String,
    verification_uri: String,
    #[serde(default)]
    verification_uri_complete: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct TokenEndpointResp {
    #[serde(default)]
    access_token: Option<String>,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    token_type: Option<String>,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    error_description: Option<String>,
}

pub(crate) enum PollOutcome {
    StillPending,
    SignedIn,
}

pub(crate) async fn compute_auth_state<H: Host>(
    host: &H,
    source: &RepoSource,
) -> RepoAuthState {
    if let Ok(Some(token)) = store::load_token(host, &source.id).await {
        return RepoAuthState::SignedIn {
            method_label: token.method_label,
            identity: token.identity,
        };
    }
    if let Ok(Some(pending)) = store::load_pending_device(host, &source.id).await {
        return RepoAuthState::PendingDevice {
            method_label: pending.method_label,
            user_code: pending.user_code,
            verification_uri: pending.verification_uri,
            verification_uri_complete: pending.verification_uri_complete,
        };
    }
    if source
        .auth
        .as_ref()
        .is_some_and(|cfg| !cfg.methods.is_empty())
    {
        RepoAuthState::SignedOut
    } else {
        RepoAuthState::None
    }
}

pub(crate) async fn discover_from_401<H: Host>(
    host: &H,
    repo_url: &str,
    headers: &BTreeMap<String, String>,
) -> Option<RepoAuthConfig> {
    let meta_url = extract_resource_metadata_url(headers)
        .unwrap_or_else(|| format!("{}/.well-known/oauth-protected-resource", origin_of(repo_url)));
    let resp = http_get_json(host, &meta_url).await.ok()?;
    let meta: ProtectedResourceMeta = serde_json::from_str(&resp.body).ok()?;
    let mut methods = meta.methods;
    for issuer in &meta.authorization_servers {
        if let Some(as_meta) = fetch_auth_server_meta(host, issuer).await {
            append_discovered_methods(issuer, &as_meta, &meta.scopes_supported, &mut methods);
        }
    }
    if methods.is_empty() {
        return None;
    }
    let mut allowed_hosts = meta.allowed_hosts;
    if allowed_hosts.is_empty()
        && let Some(host_name) = extract_url_host(repo_url)
    {
        allowed_hosts.push(host_name);
    }
    Some(RepoAuthConfig {
        required_for: RepoAuthScope::All,
        allowed_hosts,
        methods,
    })
}

fn append_discovered_methods(
    issuer: &str,
    as_meta: &AuthServerMeta,
    scopes: &[String],
    methods: &mut Vec<RepoAuthMethod>,
) {
    let host_label = extract_url_host(issuer).unwrap_or_else(|| issuer.to_owned());
    if !as_meta.authorization_endpoint.is_empty() && !as_meta.token_endpoint.is_empty() {
        methods.push(RepoAuthMethod::OAuthPkce {
            label: format!("Sign in with {host_label}"),
            icon: Some("shield-check".to_owned()),
            issuer: issuer.to_owned(),
            authorization_endpoint: as_meta.authorization_endpoint.clone(),
            token_endpoint: as_meta.token_endpoint.clone(),
            registration_endpoint: as_meta.registration_endpoint.clone(),
            client_id: String::new(),
            scopes: scopes.to_vec(),
        });
    }
    if let Some(dev_ep) = as_meta.device_authorization_endpoint.as_deref()
        && !dev_ep.is_empty()
        && !as_meta.token_endpoint.is_empty()
    {
        methods.push(RepoAuthMethod::OAuthDevice {
            label: format!("Device sign-in ({host_label})"),
            icon: Some("key-round".to_owned()),
            device_authorization_endpoint: dev_ep.to_owned(),
            token_endpoint: as_meta.token_endpoint.clone(),
            client_id: String::new(),
            scopes: scopes.to_vec(),
        });
    }
}

pub(crate) async fn start_auth<H: Host>(
    host: &H,
    source: &RepoSource,
    method_index: usize,
) -> Result<RepoAuthState, HostError> {
    let auth_cfg = source.auth.as_ref().ok_or_else(|| {
        HostError::new("no_auth", format!("{} does not require authentication.", source.name))
    })?;
    let method = auth_cfg.methods.get(method_index).ok_or_else(|| {
        HostError::new("invalid_method", "selected authentication method not found")
    })?;
    let allowed = effective_allowed_hosts(source, auth_cfg);
    match method {
        RepoAuthMethod::OAuthDevice { .. } => {
            start_device_flow(host, &source.id, method, allowed).await
        }
        RepoAuthMethod::OAuthPkce { .. } => {
            start_pkce_flow(host, &source.id, method, allowed).await
        }
        RepoAuthMethod::AccountProvider { .. } => {
            connect_account_provider(host, &source.id, method, allowed).await
        }
    }
}

async fn start_device_flow<H: Host>(
    host: &H,
    repo_id: &str,
    method: &RepoAuthMethod,
    allowed_hosts: Vec<String>,
) -> Result<RepoAuthState, HostError> {
    let RepoAuthMethod::OAuthDevice {
        label,
        device_authorization_endpoint,
        token_endpoint,
        client_id,
        scopes,
        ..
    } = method
    else {
        return Err(HostError::new("invalid_method", "expected device flow"));
    };
    if client_id.trim().is_empty() {
        return Err(HostError::new(
            "missing_client_id",
            "Device flow requires a client_id in repository auth metadata.",
        ));
    }
    let scope = scopes.join(" ");
    let form = encode_form(&[("client_id", client_id.as_str()), ("scope", scope.as_str())]);
    let resp = http_post_form(host, device_authorization_endpoint, form).await?;
    let dev: DeviceAuthResp = serde_json::from_str(&resp.body)
        .map_err(|err| HostError::new("device_auth_decode", err.to_string()))?;
    let open_target = dev
        .verification_uri_complete
        .as_deref()
        .unwrap_or(dev.verification_uri.as_str());
    let _ = open_browser(host, open_target).await;
    let pending = PendingDeviceAuth {
        method_label: label.clone(),
        device_code: dev.device_code,
        user_code: dev.user_code.clone(),
        verification_uri: dev.verification_uri.clone(),
        verification_uri_complete: dev.verification_uri_complete.clone(),
        token_endpoint: token_endpoint.clone(),
        client_id: client_id.clone(),
        allowed_hosts,
    };
    store::save_pending_device(host, repo_id, &pending).await?;
    Ok(RepoAuthState::PendingDevice {
        method_label: label.clone(),
        user_code: dev.user_code,
        verification_uri: dev.verification_uri,
        verification_uri_complete: dev.verification_uri_complete,
    })
}

pub(crate) async fn poll_device_auth<H: Host>(
    host: &H,
    repo_id: &str,
) -> Result<PollOutcome, HostError> {
    let pending = store::load_pending_device(host, repo_id)
        .await?
        .ok_or_else(|| HostError::new("no_pending_auth", "No pending device sign-in."))?;
    let form = encode_form(&[
        ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
        ("device_code", pending.device_code.as_str()),
        ("client_id", pending.client_id.as_str()),
    ]);
    let resp = http_post_form(host, &pending.token_endpoint, form).await?;
    let parsed: TokenEndpointResp = serde_json::from_str(&resp.body)
        .map_err(|err| HostError::new("token_decode", err.to_string()))?;
    if let Some(access_token) = parsed.access_token.filter(|t| !t.trim().is_empty()) {
        let token = StoredAuthToken {
            scheme: normalize_scheme(parsed.token_type.as_deref()),
            access_token,
            refresh_token: parsed.refresh_token,
            token_endpoint: Some(pending.token_endpoint),
            client_id: Some(pending.client_id),
            allowed_hosts: pending.allowed_hosts,
            method_label: pending.method_label.clone(),
            identity: None,
            account_service: None,
        };
        store::save_token(host, repo_id, &token).await?;
        let _ = store::delete_pending_device(host, repo_id).await;
        return Ok(PollOutcome::SignedIn);
    }
    match parsed.error.as_deref() {
        Some("authorization_pending" | "slow_down") => Ok(PollOutcome::StillPending),
        Some(code) => {
            let _ = store::delete_pending_device(host, repo_id).await;
            let detail = parsed.error_description.unwrap_or_else(|| code.to_owned());
            Err(HostError::new("device_auth_failed", detail))
        }
        None => Err(HostError::new("token_error", "empty token endpoint response")),
    }
}

struct PkceSession {
    label: String,
    token_ep: String,
    client_id: String,
    redirect_uri: String,
    verifier: String,
    allowed_hosts: Vec<String>,
}

async fn start_pkce_flow<H: Host>(
    host: &H,
    repo_id: &str,
    method: &RepoAuthMethod,
    allowed_hosts: Vec<String>,
) -> Result<RepoAuthState, HostError> {
    let RepoAuthMethod::OAuthPkce {
        label,
        issuer,
        authorization_endpoint,
        token_endpoint,
        registration_endpoint,
        client_id,
        scopes,
        ..
    } = method
    else {
        return Err(HostError::new("invalid_method", "expected pkce flow"));
    };
    let (auth_ep, token_ep, reg_ep) = resolve_pkce_endpoints(
        host,
        issuer,
        authorization_endpoint,
        token_endpoint,
        registration_endpoint.as_deref(),
    )
    .await?;
    let loopback = start_pkce_loopback(host).await?;
    let effective_client_id =
        resolve_pkce_client_id(host, client_id, reg_ep.as_deref(), &loopback.redirect_uri).await?;
    let verifier = random_urlsafe(32)?;
    let state = random_urlsafe(24)?;
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let scope = scopes.join(" ");
    let auth_url = build_authorize_url(
        &auth_ep,
        &[
            ("response_type", "code"),
            ("client_id", &effective_client_id),
            ("redirect_uri", &loopback.redirect_uri),
            ("scope", &scope),
            ("state", &state),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
        ],
    );
    open_browser(host, &auth_url).await?;
    let session = PkceSession {
        label: label.clone(),
        token_ep,
        client_id: effective_client_id,
        redirect_uri: loopback.redirect_uri,
        verifier,
        allowed_hosts,
    };
    finish_pkce_flow(host, repo_id, loopback.callback_id, &state, session).await
}

async fn start_pkce_loopback<H: Host>(host: &H) -> Result<StartLoopbackRes, HostError> {
    call_json(
        host,
        services::BROWSER_AUTH,
        "start_loopback_callback",
        &StartLoopbackReq {
            path: Some("/callback".to_owned()),
            port: None,
        },
    )
    .await
}

async fn finish_pkce_flow<H: Host>(
    host: &H,
    repo_id: &str,
    callback_id: String,
    expected_state: &str,
    session: PkceSession,
) -> Result<RepoAuthState, HostError> {
    let callback: AwaitLoopbackRes = call_json(
        host,
        services::BROWSER_AUTH,
        "await_loopback_callback",
        &AwaitLoopbackReq {
            callback_id,
            timeout_ms: Some(LOOPBACK_TIMEOUT_MS),
        },
    )
    .await?;
    let code = validate_pkce_callback(&callback.params, expected_state)?;
    let token_resp = exchange_pkce_code(host, &session, &code).await?;
    let token = StoredAuthToken {
        scheme: normalize_scheme(token_resp.token_type.as_deref()),
        access_token: token_resp
            .access_token
            .ok_or_else(|| HostError::new("token_missing", "missing access_token"))?,
        refresh_token: token_resp.refresh_token,
        token_endpoint: Some(session.token_ep),
        client_id: Some(session.client_id),
        allowed_hosts: session.allowed_hosts,
        method_label: session.label.clone(),
        identity: None,
        account_service: None,
    };
    store::save_token(host, repo_id, &token).await?;
    let _ = store::delete_pending_device(host, repo_id).await;
    Ok(RepoAuthState::SignedIn {
        method_label: session.label,
        identity: None,
    })
}

async fn resolve_pkce_endpoints<H: Host>(
    host: &H,
    issuer: &str,
    auth_ep: &str,
    token_ep: &str,
    reg_ep: Option<&str>,
) -> Result<(String, String, Option<String>), HostError> {
    if !auth_ep.trim().is_empty() && !token_ep.trim().is_empty() {
        return Ok((
            auth_ep.to_owned(),
            token_ep.to_owned(),
            reg_ep.map(str::to_owned),
        ));
    }
    let discovered = fetch_auth_server_meta(host, issuer)
        .await
        .ok_or_else(|| HostError::new("discovery_failed", format!("Could not discover OAuth metadata for {issuer}.")))?;
    if discovered.authorization_endpoint.is_empty() || discovered.token_endpoint.is_empty() {
        return Err(HostError::new(
            "discovery_failed",
            "OAuth server metadata is missing authorization or token endpoint.",
        ));
    }
    Ok((
        discovered.authorization_endpoint,
        discovered.token_endpoint,
        reg_ep
            .map(str::to_owned)
            .or(discovered.registration_endpoint),
    ))
}

async fn resolve_pkce_client_id<H: Host>(
    host: &H,
    configured: &str,
    reg_ep: Option<&str>,
    redirect_uri: &str,
) -> Result<String, HostError> {
    if !configured.trim().is_empty() {
        return Ok(configured.trim().to_owned());
    }
    let endpoint = reg_ep.ok_or_else(|| {
        HostError::new(
            "missing_client_id",
            "OAuth server has no client_id and does not advertise dynamic client registration.",
        )
    })?;
    let body = serde_json::to_string(&json!({
        "client_name": "Nacho",
        "redirect_uris": [redirect_uri],
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "token_endpoint_auth_method": "none"
    }))
    .map_err(|err| HostError::new("encode", err.to_string()))?;
    let mut headers = BTreeMap::new();
    headers.insert("content-type".to_owned(), "application/json".to_owned());
    headers.insert("accept".to_owned(), "application/json".to_owned());
    headers.insert("user-agent".to_owned(), USER_AGENT.to_owned());
    let req = HttpRequest {
        method: "POST".to_owned(),
        url: endpoint.to_owned(),
        headers,
        body: Some(body),
        timeout_ms: None,
    };
    let resp: HttpResponse = call_json(host, services::HTTP, "request", &req).await?;
    if !(200..300).contains(&resp.status) {
        return Err(HostError::new(
            "dcr_failed",
            format!("Dynamic client registration failed (HTTP {}).", resp.status),
        ));
    }
    let val: Value = serde_json::from_str(&resp.body)
        .map_err(|err| HostError::new("dcr_decode", err.to_string()))?;
    val.get("client_id")
        .and_then(Value::as_str)
        .filter(|id| !id.trim().is_empty())
        .map(str::to_owned)
        .ok_or_else(|| HostError::new("dcr_failed", "registration response missing client_id"))
}

fn validate_pkce_callback(
    params: &BTreeMap<String, String>,
    expected_state: &str,
) -> Result<String, HostError> {
    if let Some(error) = params.get("error") {
        let desc = params
            .get("error_description")
            .cloned()
            .unwrap_or_else(|| error.clone());
        return Err(HostError::new("oauth_denied", desc));
    }
    if params.get("state").map(String::as_str) != Some(expected_state) {
        return Err(HostError::new("state_mismatch", "OAuth state verification failed."));
    }
    params
        .get("code")
        .filter(|code| !code.trim().is_empty())
        .cloned()
        .ok_or_else(|| HostError::new("missing_code", "OAuth callback did not include a code."))
}

async fn exchange_pkce_code<H: Host>(
    host: &H,
    session: &PkceSession,
    code: &str,
) -> Result<TokenEndpointResp, HostError> {
    let form = encode_form(&[
        ("grant_type", "authorization_code"),
        ("code", code),
        ("redirect_uri", session.redirect_uri.as_str()),
        ("client_id", session.client_id.as_str()),
        ("code_verifier", session.verifier.as_str()),
    ]);
    let resp = http_post_form(host, &session.token_ep, form).await?;
    let parsed: TokenEndpointResp = serde_json::from_str(&resp.body)
        .map_err(|err| HostError::new("token_decode", err.to_string()))?;
    if let Some(err) = parsed.error {
        let detail = parsed.error_description.unwrap_or(err);
        return Err(HostError::new("token_exchange_failed", detail));
    }
    Ok(parsed)
}

async fn connect_account_provider<H: Host>(
    host: &H,
    repo_id: &str,
    method: &RepoAuthMethod,
    repo_allowed_hosts: Vec<String>,
) -> Result<RepoAuthState, HostError> {
    let RepoAuthMethod::AccountProvider {
        label,
        account_id,
        scopes,
        ..
    } = method
    else {
        return Err(HostError::new("invalid_method", "expected account provider"));
    };
    let (service, cred) =
        fetch_account_credential(host, account_id, scopes, &repo_allowed_hosts).await?;
    let intersection: Vec<String> = repo_allowed_hosts
        .into_iter()
        .filter(|h| cred.allowed_hosts.iter().any(|ch| ch.eq_ignore_ascii_case(h)))
        .collect();
    if intersection.is_empty() {
        return Err(HostError::new(
            "host_not_allowed",
            format!("Account `{account_id}` refused to authorize this repository's hosts."),
        ));
    }
    let token = StoredAuthToken {
        scheme: cred.scheme,
        access_token: String::new(),
        refresh_token: None,
        token_endpoint: None,
        client_id: None,
        allowed_hosts: intersection,
        method_label: label.to_owned(),
        identity: cred.identity.clone(),
        account_service: Some(service),
    };
    store::save_token(host, repo_id, &token).await?;
    let _ = store::delete_pending_device(host, repo_id).await;
    Ok(RepoAuthState::SignedIn {
        method_label: label.to_owned(),
        identity: cred.identity,
    })
}

async fn fetch_account_credential<H: Host>(
    host: &H,
    account_id: &str,
    scopes: &[String],
    repo_allowed_hosts: &[String],
) -> Result<(String, AccountCredentialRes), HostError> {
    let listed: ListAccountsRes = call_json(host, services::ACCOUNTS, "list", &Value::Null).await?;
    let provider = listed
        .accounts
        .into_iter()
        .find(|acc| acc.id == account_id)
        .ok_or_else(|| {
            HostError::new(
                "account_missing",
                format!("Account provider `{account_id}` is not installed."),
            )
        })?;
    let probe_host = repo_allowed_hosts
        .first()
        .cloned()
        .ok_or_else(|| HostError::new("no_allowed_hosts", "Repository declares no allowed hosts."))?;
    let cred: AccountCredentialRes = call_json(
        host,
        &provider.service,
        "get_credential",
        &AccountCredentialReq {
            host: probe_host,
            scopes: scopes.to_vec(),
        },
    )
    .await?;
    Ok((provider.service, cred))
}

pub(crate) async fn resolve_auth_header<H: Host>(
    host: &H,
    repo_id: &str,
    target_url: &str,
) -> Result<Option<String>, HostError> {
    let Some(token) = store::load_token(host, repo_id).await? else {
        return Ok(None);
    };
    let Some(target_host) = extract_url_host(target_url) else {
        return Ok(None);
    };
    if !token
        .allowed_hosts
        .iter()
        .any(|allowed| allowed.eq_ignore_ascii_case(&target_host))
    {
        return Ok(None);
    }
    if let Some(svc) = token.account_service.as_deref() {
        let cred: AccountCredentialRes = call_json(
            host,
            svc,
            "get_credential",
            &AccountCredentialReq {
                host: target_host,
                scopes: Vec::new(),
            },
        )
        .await?;
        return Ok(Some(format!("{} {}", cred.scheme, cred.token)));
    }
    if token.access_token.trim().is_empty() {
        return Ok(None);
    }
    Ok(Some(format!("{} {}", token.scheme, token.access_token)))
}

pub(crate) async fn try_refresh_token<H: Host>(host: &H, repo_id: &str) -> bool {
    let Ok(Some(mut token)) = store::load_token(host, repo_id).await else {
        return false;
    };
    let (Some(refresh), Some(endpoint)) = (
        token.refresh_token.as_deref(),
        token.token_endpoint.as_deref(),
    ) else {
        return false;
    };
    let client_id = token.client_id.as_deref().unwrap_or_default();
    let form = encode_form(&[
        ("grant_type", "refresh_token"),
        ("refresh_token", refresh),
        ("client_id", client_id),
    ]);
    let Ok(resp) = http_post_form(host, endpoint, form).await else {
        return false;
    };
    let Ok(parsed) = serde_json::from_str::<TokenEndpointResp>(&resp.body) else {
        return false;
    };
    let Some(new_access) = parsed.access_token.filter(|t| !t.trim().is_empty()) else {
        return false;
    };
    token.access_token = new_access;
    if let Some(rotated) = parsed.refresh_token.filter(|t| !t.trim().is_empty()) {
        token.refresh_token = Some(rotated);
    }
    store::save_token(host, repo_id, &token).await.is_ok()
}

pub(crate) async fn sign_out<H: Host>(host: &H, repo_id: &str) -> Result<(), HostError> {
    let _ = store::delete_token(host, repo_id).await;
    let _ = store::delete_pending_device(host, repo_id).await;
    Ok(())
}

async fn fetch_auth_server_meta<H: Host>(host: &H, issuer: &str) -> Option<AuthServerMeta> {
    let base = issuer.trim_end_matches('/');
    let urls = [
        format!("{base}/.well-known/oauth-authorization-server"),
        format!("{base}/.well-known/openid-configuration"),
    ];
    for url in urls {
        if let Ok(resp) = http_get_json(host, &url).await
            && let Ok(meta) = serde_json::from_str::<AuthServerMeta>(&resp.body)
        {
            return Some(meta);
        }
    }
    None
}

async fn open_browser<H: Host>(host: &H, url: &str) -> Result<(), HostError> {
    let req = OpenUrlReq {
        url: url.to_owned(),
    };
    let _: Value = call_json(host, services::BROWSER_AUTH, "open_url", &req).await?;
    Ok(())
}

async fn http_get_json<H: Host>(host: &H, url: &str) -> Result<HttpResponse, HostError> {
    let mut headers = BTreeMap::new();
    headers.insert("accept".to_owned(), "application/json".to_owned());
    headers.insert("user-agent".to_owned(), USER_AGENT.to_owned());
    let req = HttpRequest {
        method: "GET".to_owned(),
        url: url.to_owned(),
        headers,
        body: None,
        timeout_ms: None,
    };
    let resp: HttpResponse = call_json(host, services::HTTP, "request", &req).await?;
    if !(200..300).contains(&resp.status) {
        return Err(HostError::new(
            "http_status",
            format!("HTTP {} fetching {url}", resp.status),
        ));
    }
    Ok(resp)
}

async fn http_post_form<H: Host>(
    host: &H,
    url: &str,
    form_body: String,
) -> Result<HttpResponse, HostError> {
    let mut headers = BTreeMap::new();
    headers.insert(
        "content-type".to_owned(),
        "application/x-www-form-urlencoded".to_owned(),
    );
    headers.insert("accept".to_owned(), "application/json".to_owned());
    headers.insert("user-agent".to_owned(), USER_AGENT.to_owned());
    let req = HttpRequest {
        method: "POST".to_owned(),
        url: url.to_owned(),
        headers,
        body: Some(form_body),
        timeout_ms: None,
    };
    let resp: HttpResponse = call_json(host, services::HTTP, "request", &req).await?;
    if !(200..500).contains(&resp.status) {
        return Err(HostError::new(
            "http_status",
            format!("HTTP {} posting to {url}", resp.status),
        ));
    }
    Ok(resp)
}

fn effective_allowed_hosts(source: &RepoSource, cfg: &RepoAuthConfig) -> Vec<String> {
    if !cfg.allowed_hosts.is_empty() {
        return cfg.allowed_hosts.clone();
    }
    extract_url_host(&source.url).into_iter().collect()
}

fn extract_resource_metadata_url(headers: &BTreeMap<String, String>) -> Option<String> {
    let header_val = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("www-authenticate"))
        .map(|(_, v)| v.as_str())?;
    let idx = header_val.find("resource_metadata=")?;
    let rest = &header_val[idx + "resource_metadata=".len()..];
    if let Some(quoted) = rest.strip_prefix('"') {
        let end = quoted.find('"')?;
        return Some(quoted[..end].to_owned());
    }
    let end = rest.find([',', ' ']).unwrap_or(rest.len());
    let value = rest[..end].trim();
    if value.is_empty() {
        None
    } else {
        Some(value.to_owned())
    }
}

fn origin_of(url: &str) -> String {
    let trimmed = url.trim();
    let Some(scheme_end) = trimmed.find("://") else {
        return trimmed.trim_end_matches('/').to_owned();
    };
    let after_scheme = &trimmed[scheme_end + 3..];
    let path_start = after_scheme.find('/').unwrap_or(after_scheme.len());
    trimmed[..scheme_end + 3 + path_start].to_owned()
}

pub(crate) fn extract_url_host(url: &str) -> Option<String> {
    let without_scheme = url
        .trim()
        .strip_prefix("https://")
        .or_else(|| url.trim().strip_prefix("http://"))?;
    let authority = without_scheme.split('/').next()?;
    let host = authority.split(':').next()?.trim().to_ascii_lowercase();
    if host.is_empty() { None } else { Some(host) }
}

fn normalize_scheme(raw: Option<&str>) -> String {
    match raw.map(str::trim) {
        Some(s) if s.eq_ignore_ascii_case("bearer") || s.is_empty() => "Bearer".to_owned(),
        Some(other) => other.to_owned(),
        None => "Bearer".to_owned(),
    }
}

fn random_urlsafe(byte_len: usize) -> Result<String, HostError> {
    let mut buf = vec![0u8; byte_len];
    fill_random(&mut buf)?;
    Ok(URL_SAFE_NO_PAD.encode(&buf))
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn fill_random(buf: &mut [u8]) -> Result<(), HostError> {
    getrandom::fill(buf).map_err(|err| HostError::new("rng", err.to_string()))
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn fill_random(_: &mut [u8]) -> Result<(), HostError> {
    Err(HostError::new(
        "rng",
        "Browser sign-in is unavailable because this host has no secure randomness.",
    ))
}

fn build_authorize_url(base: &str, params: &[(&str, &str)]) -> String {
    let sep = if base.contains('?') { '&' } else { '?' };
    format!("{base}{sep}{}", encode_form(params))
}

fn encode_form(pairs: &[(&str, &str)]) -> String {
    pairs
        .iter()
        .filter(|(_, v)| !v.is_empty())
        .map(|(k, v)| format!("{}={}", percent_encode(k), percent_encode(v)))
        .collect::<Vec<_>>()
        .join("&")
}

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            use std::fmt::Write as _;
            let _ = write!(&mut out, "%{byte:02X}");
        }
    }
    out
}

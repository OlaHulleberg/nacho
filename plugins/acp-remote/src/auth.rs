use std::collections::BTreeMap;

use nacho_contracts::acp_remote::{
    AcpAuthAttempt, AcpAuthPollReq, AcpAuthSetKeyReq, AcpAuthState, AcpAuthStatus,
    AcpAuthSubmitReq, AcpHarnessAuthReq, AcpHarnessProfile, AcpHostEndpoint, AcpProxyAuthKeyReq,
    AcpProxyAuthRespondReq, AcpProxyAuthStartReq, AcpProxyAuthStatusReq, AcpRemoteConfig,
};
use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::services;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::api::{
    append_url_path, emit_updated, find_harness, load_config, resolve_active_endpoint,
    resolve_active_endpoint_opt, sync_provider_preset,
};
use crate::host::{Host, HostError, call_json, encode};
use crate::integrations;
use crate::manifest::{NAMESPACE, STATIC_HOST_ID};
use crate::models;
use crate::store;
use crate::updates;

const AUTH_CACHE_KEY: &str = "auth_statuses";
const SESSION_EXPIRED_DETAIL: &str = "Session expired — sign in again";
const MAX_TURN_ANSWER_AUTH_LEN: usize = 512;
pub(crate) const PROXY_JSON_TIMEOUT_MS: u64 = 45_000;
pub(crate) const PROXY_INSTALL_TIMEOUT_MS: u64 = 240_000;

pub(crate) fn proxy_timeout(harness: &AcpHarnessProfile) -> u64 {
    probe_timeout(std::slice::from_ref(harness), PROXY_JSON_TIMEOUT_MS)
}

pub(crate) fn probe_timeout(harnesses: &[AcpHarnessProfile], default: u64) -> u64 {
    if harnesses.iter().any(|h| h.update.as_ref().is_some_and(|s| s.min_major_version.is_some())) {
        PROXY_INSTALL_TIMEOUT_MS
    } else {
        default
    }
}

pub(crate) fn looks_like_auth_error(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    const PHRASES: [&str; 11] = [
        "authentication required",
        "failed to authenticate",
        "oauth session expired",
        "oauth token has expired",
        "authentication failed",
        "not logged in",
        "session expired",
        "please run /login",
        "invalid_grant",
        "unauthorized",
        "token expired",
    ];
    PHRASES.iter().any(|phrase| lower.contains(phrase))
}

pub(crate) fn looks_like_turn_answer_auth_error(answer: &str) -> bool {
    let trimmed = answer.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_TURN_ANSWER_AUTH_LEN {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    const TURN_ANSWER_PHRASES: [&str; 5] = [
        "failed to authenticate",
        "oauth session expired",
        "oauth token has expired",
        "authentication failed",
        "please run /login",
    ];
    lower.starts_with("not logged in")
        || TURN_ANSWER_PHRASES
            .iter()
            .any(|phrase| lower.contains(phrase))
}

pub(crate) async fn mark_session_expired<H: Host>(
    host: &H,
    cfg: &AcpRemoteConfig,
    host_id: &str,
    harness_id: &str,
) {
    let status = AcpAuthStatus {
        harness_id: harness_id.to_owned(),
        host_id: host_id.to_owned(),
        state: AcpAuthState::SignedOut,
        identity: None,
        detail: Some(SESSION_EXPIRED_DETAIL.to_owned()),
        checked_at_ms: Some(updates::now_epoch_ms()),
    };
    let _ = save_cached_status(host, &status).await;
    models::clear_cached_catalog(host, host_id, harness_id).await;
    sync_provider_preset(host, cfg).await;
    let _ = emit_updated(host).await;
}

type AuthCacheMap = BTreeMap<String, AcpAuthStatus>;

pub(crate) struct ProxyCall<'a, Req> {
    pub path: &'a str,
    pub body: &'a Req,
    pub timeout_ms: Option<u64>,
}

impl<'a, Req> ProxyCall<'a, Req> {
    pub(crate) fn new(path: &'a str, body: &'a Req) -> Self {
        Self {
            path,
            body,
            timeout_ms: Some(PROXY_JSON_TIMEOUT_MS),
        }
    }

    pub(crate) fn with_timeout(mut self, timeout_ms: u64) -> Self {
        self.timeout_ms = Some(timeout_ms);
        self
    }
}

enum ProxyPostError {
    Retryable(HostError),
    Fatal(HostError),
}

impl ProxyPostError {
    fn into_host_error(self) -> HostError {
        match self {
            Self::Retryable(err) | Self::Fatal(err) => err,
        }
    }
}

fn cache_key(host_id: &str, harness_id: &str) -> String {
    format!("{host_id}:{harness_id}")
}

pub(crate) async fn load_cached_statuses<H: Host>(
    host: &H,
    host_id: &str,
) -> Vec<AcpAuthStatus> {
    let map: AuthCacheMap = store::get(host, NAMESPACE, AUTH_CACHE_KEY)
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
    let prefix = format!("{host_id}:");
    map.into_iter()
        .filter(|(k, _)| k.starts_with(&prefix))
        .map(|(_, v)| v)
        .collect()
}

pub(crate) async fn load_cached_status<H: Host>(
    host: &H,
    host_id: &str,
    harness_id: &str,
) -> Option<AcpAuthStatus> {
    let map: AuthCacheMap = store::get(host, NAMESPACE, AUTH_CACHE_KEY)
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
    map.get(&cache_key(host_id, harness_id)).cloned()
}

pub(crate) async fn save_cached_status<H: Host>(
    host: &H,
    status: &AcpAuthStatus,
) -> Result<(), HostError> {
    let mut map: AuthCacheMap = store::get(host, NAMESPACE, AUTH_CACHE_KEY)
        .await?
        .unwrap_or_default();
    map.insert(cache_key(&status.host_id, &status.harness_id), status.clone());
    store::put(host, NAMESPACE, AUTH_CACHE_KEY, &map).await
}

pub(crate) async fn save_cached_statuses_batch<H: Host>(
    host: &H,
    statuses: &[AcpAuthStatus],
) -> Result<(), HostError> {
    if statuses.is_empty() {
        return Ok(());
    }
    let mut map: AuthCacheMap = store::get(host, NAMESPACE, AUTH_CACHE_KEY)
        .await?
        .unwrap_or_default();
    for status in statuses {
        map.insert(cache_key(&status.host_id, &status.harness_id), status.clone());
    }
    store::put(host, NAMESPACE, AUTH_CACHE_KEY, &map).await
}

pub(crate) async fn probe_status_on_endpoint<H: Host>(
    host: &H,
    endpoint: &AcpHostEndpoint,
    harness: &nacho_contracts::acp_remote::AcpHarnessProfile,
) -> Result<AcpAuthStatus, HostError> {
    let body = AcpProxyAuthStatusReq {
        harness: harness.clone(),
    };
    let mut status: AcpAuthStatus = post_proxy_json_attempt(
        host,
        endpoint,
        "/v1/auth/status",
        &body,
        Some(proxy_timeout(harness)),
    )
    .await
    .map_err(ProxyPostError::into_host_error)?;
    status.host_id = endpoint.host_id.clone();
    if status.checked_at_ms.is_none() {
        status.checked_at_ms = Some(updates::now_epoch_ms());
    }
    Ok(status)
}

pub(crate) async fn auth_status<H: Host>(
    host: &H,
    req: AcpHarnessAuthReq,
) -> Result<Value, HostError> {
    let cfg = load_config(host).await?;
    let harness = find_harness(host, &cfg, &req.harness_id).await?;
    if harness
        .auth
        .as_ref()
        .is_some_and(|spec| spec.integration_api.is_some())
    {
        let status =
            integrations::refresh_integrations_for_status(host, &cfg, &harness, false).await?;
        return encode(&status);
    }
    let body = AcpProxyAuthStatusReq {
        harness: harness.clone(),
    };
    let (endpoint, mut status): (AcpHostEndpoint, AcpAuthStatus) = post_proxy_json_with_retry(
        host,
        &cfg,
        ProxyCall::new("/v1/auth/status", &body).with_timeout(proxy_timeout(&body.harness)),
    )
    .await?;
    status.host_id = endpoint.host_id.clone();
    if status.checked_at_ms.is_none() {
        status.checked_at_ms = Some(updates::now_epoch_ms());
    }
    let was_signed_in = load_cached_status(host, &endpoint.host_id, &harness.id)
        .await
        .is_some_and(|prev| prev.state == AcpAuthState::SignedIn);
    if status.state == AcpAuthState::SignedIn {
        let model_note =
            resolve_signed_in_model_note(host, &endpoint, &harness, !was_signed_in).await;
        status.detail = Some(format_auth_summary(&harness.label, &status, &model_note));
    } else if status.state == AcpAuthState::SignedOut {
        models::clear_cached_catalog(host, &endpoint.host_id, &harness.id).await;
    }
    save_cached_status(host, &status).await?;
    sync_provider_preset(host, &cfg).await;
    updates::maybe_schedule_piggyback(host, &endpoint, Some(&harness.id)).await;
    emit_updated(host).await?;
    encode(&status)
}

pub(crate) async fn start_auth<H: Host>(
    host: &H,
    req: AcpHarnessAuthReq,
) -> Result<Value, HostError> {
    let cfg = load_config(host).await?;
    let harness = find_harness(host, &cfg, &req.harness_id).await?;
    let body = AcpProxyAuthStartReq {
        harness,
        timeout_secs: Some(600),
    };
    let path = if body.harness.launch.code_login.is_some() {
        "/v1/auth/code/start"
    } else {
        "/v1/auth/start"
    };
    let (endpoint, mut attempt): (AcpHostEndpoint, AcpAuthAttempt) = post_proxy_json_with_retry(
        host,
        &cfg,
        ProxyCall::new(path, &body).with_timeout(proxy_timeout(&body.harness)),
    )
    .await?;
    attempt.host_id = endpoint.host_id.clone();
    if attempt.state == AcpAuthState::SignedIn {
        persist_attempt_success(host, &cfg, &endpoint, &attempt).await;
    }
    encode(&attempt)
}

pub(crate) async fn poll_auth<H: Host>(host: &H, req: AcpAuthPollReq) -> Result<Value, HostError> {
    let cfg = load_config(host).await?;
    let path = format!("/v1/auth/{}/poll", req.attempt_id);
    let body = json!({});
    let (endpoint, mut attempt): (AcpHostEndpoint, AcpAuthAttempt) =
        post_proxy_json_with_retry(host, &cfg, ProxyCall::new(&path, &body)).await?;
    attempt.host_id = endpoint.host_id.clone();
    if attempt.state == AcpAuthState::SignedIn {
        persist_attempt_success(host, &cfg, &endpoint, &attempt).await;
    }
    encode(&attempt)
}

pub(crate) async fn submit_auth<H: Host>(
    host: &H,
    req: AcpAuthSubmitReq,
) -> Result<Value, HostError> {
    let cfg = load_config(host).await?;
    let path = format!("/v1/auth/{}/respond", req.attempt_id);
    let body = AcpProxyAuthRespondReq {
        response: req.response,
    };
    let (endpoint, mut attempt): (AcpHostEndpoint, AcpAuthAttempt) =
        post_proxy_json_with_retry(host, &cfg, ProxyCall::new(&path, &body))
            .await?;
    attempt.host_id = endpoint.host_id.clone();
    if attempt.state == AcpAuthState::SignedIn {
        persist_attempt_success(host, &cfg, &endpoint, &attempt).await;
    }
    encode(&attempt)
}

pub(crate) async fn cancel_auth<H: Host>(
    host: &H,
    req: AcpAuthPollReq,
) -> Result<Value, HostError> {
    let cfg = load_config(host).await?;
    let path = format!("/v1/auth/{}/cancel", req.attempt_id);
    let body = json!({});
    let (_, _): (AcpHostEndpoint, Value) =
        post_proxy_json_with_retry(host, &cfg, ProxyCall::new(&path, &body)).await?;
    Ok(json!({ "ok": true }))
}

pub(crate) async fn set_auth_key<H: Host>(
    host: &H,
    req: AcpAuthSetKeyReq,
) -> Result<Value, HostError> {
    let cfg = load_config(host).await?;
    let harness = find_harness(host, &cfg, &req.harness_id).await?;
    let body = AcpProxyAuthKeyReq {
        harness: harness.clone(),
        secret: req.secret,
    };
    let (endpoint, mut status): (AcpHostEndpoint, AcpAuthStatus) = post_proxy_json_with_retry(
        host,
        &cfg,
        ProxyCall::new("/v1/auth/key", &body).with_timeout(proxy_timeout(&body.harness)),
    )
    .await?;
    status.host_id = endpoint.host_id.clone();
    if status.checked_at_ms.is_none() {
        status.checked_at_ms = Some(updates::now_epoch_ms());
    }
    if status.state == AcpAuthState::SignedIn {
        let model_note = refresh_models_on_sign_in(host, &endpoint, &harness, true).await;
        status.detail = Some(format_auth_summary(&harness.label, &status, &model_note));
    } else if status.state == AcpAuthState::SignedOut {
        models::clear_cached_catalog(host, &endpoint.host_id, &harness.id).await;
    }
    save_cached_status(host, &status).await?;
    sync_provider_preset(host, &cfg).await;
    emit_updated(host).await?;
    encode(&status)
}

pub(crate) async fn logout_auth<H: Host>(
    host: &H,
    req: AcpHarnessAuthReq,
) -> Result<Value, HostError> {
    let cfg = load_config(host).await?;
    let harness = find_harness(host, &cfg, &req.harness_id).await?;
    let body = AcpProxyAuthStatusReq {
        harness: harness.clone(),
    };
    let (endpoint, mut status): (AcpHostEndpoint, AcpAuthStatus) = post_proxy_json_with_retry(
        host,
        &cfg,
        ProxyCall::new("/v1/auth/logout", &body).with_timeout(proxy_timeout(&body.harness)),
    )
    .await?;
    status.host_id = endpoint.host_id.clone();
    if status.checked_at_ms.is_none() {
        status.checked_at_ms = Some(updates::now_epoch_ms());
    }
    save_cached_status(host, &status).await?;
    models::clear_cached_catalog(host, &endpoint.host_id, &harness.id).await;
    sync_provider_preset(host, &cfg).await;
    emit_updated(host).await?;
    encode(&status)
}

async fn persist_attempt_success<H: Host>(
    host: &H,
    cfg: &AcpRemoteConfig,
    endpoint: &AcpHostEndpoint,
    attempt: &AcpAuthAttempt,
) {
    let mut status = AcpAuthStatus {
        harness_id: attempt.harness_id.clone(),
        host_id: endpoint.host_id.clone(),
        state: AcpAuthState::SignedIn,
        identity: attempt.identity.clone(),
        detail: attempt.detail.clone(),
        checked_at_ms: Some(updates::now_epoch_ms()),
    };
    if let Ok(harness) = find_harness(host, cfg, &attempt.harness_id).await {
        if harness
            .auth
            .as_ref()
            .is_some_and(|spec| spec.integration_api.is_some())
        {
            let _ = integrations::refresh_integrations_for_status(host, cfg, &harness, true).await;
            return;
        }
        let model_note = refresh_models_on_sign_in(host, endpoint, &harness, true).await;
        status.detail = Some(format_auth_summary(&harness.label, &status, &model_note));
    }
    let _ = save_cached_status(host, &status).await;
    sync_provider_preset(host, cfg).await;
    let _ = emit_updated(host).await;
}

pub(crate) async fn resolve_signed_in_model_note<H: Host>(
    host: &H,
    endpoint: &AcpHostEndpoint,
    harness: &nacho_contracts::acp_remote::AcpHarnessProfile,
    clear_stale: bool,
) -> Result<usize, String> {
    if !clear_stale
        && let Some(cached) =
            models::load_cached_catalog(host, &endpoint.host_id, &harness.id).await
        && !cached.models.is_empty()
    {
        return Ok(cached.models.len());
    }
    refresh_models_on_sign_in(host, endpoint, harness, clear_stale).await
}

pub(crate) async fn refresh_models_on_sign_in<H: Host>(
    host: &H,
    endpoint: &AcpHostEndpoint,
    harness: &nacho_contracts::acp_remote::AcpHarnessProfile,
    clear_stale: bool,
) -> Result<usize, String> {
    if clear_stale {
        models::clear_cached_catalog(host, &endpoint.host_id, &harness.id).await;
    }
    sync_discovered_models(host, endpoint, harness, clear_stale).await
}

pub(crate) async fn sync_discovered_models<H: Host>(
    host: &H,
    endpoint: &AcpHostEndpoint,
    harness: &nacho_contracts::acp_remote::AcpHarnessProfile,
    force: bool,
) -> Result<usize, String> {
    match models::fetch_and_cache(host, endpoint, harness, force).await {
        Ok(cat) => Ok(cat.models.len()),
        Err(err) => Err(err.message),
    }
}

pub(crate) fn format_auth_summary(
    label: &str,
    status: &AcpAuthStatus,
    model_note: &Result<usize, String>,
) -> String {
    let base = match status.identity.as_deref() {
        Some(id) if !id.trim().is_empty() => format!("{label}: signed in ({id})"),
        _ => format!("{label}: signed in"),
    };
    match model_note {
        Ok(n) if *n > 0 => format!("{base} · {n} models"),
        Ok(_) => format!("{base} · no models reported"),
        Err(err) => format!("{base} · {err}"),
    }
}

pub(crate) async fn post_proxy_json_with_retry<H, Req, Res>(
    host: &H,
    cfg: &AcpRemoteConfig,
    call: ProxyCall<'_, Req>,
) -> Result<(AcpHostEndpoint, Res), HostError>
where
    H: Host,
    Req: Serialize,
    Res: DeserializeOwned,
{
    let endpoint = resolve_active_endpoint(host, cfg, None).await?;
    match post_proxy_json_attempt(host, &endpoint, call.path, call.body, call.timeout_ms).await {
        Ok(res) => Ok((endpoint, res)),
        Err(ProxyPostError::Retryable(_)) if cfg.active_host_id != STATIC_HOST_ID => {
            let refreshed = resolve_active_endpoint_opt(host, cfg, None, true).await?;
            let res =
                post_proxy_json_attempt(host, &refreshed, call.path, call.body, call.timeout_ms)
                    .await
                    .map_err(ProxyPostError::into_host_error)?;
            Ok((refreshed, res))
        }
        Err(err) => Err(err.into_host_error()),
    }
}

pub(crate) async fn post_proxy_json_on_endpoint<H, Req, Res>(
    host: &H,
    endpoint: &AcpHostEndpoint,
    path: &str,
    body: &Req,
    timeout_ms: Option<u64>,
) -> Result<Res, HostError>
where
    H: Host,
    Req: Serialize,
    Res: DeserializeOwned,
{
    post_proxy_json_attempt(host, endpoint, path, body, timeout_ms)
        .await
        .map_err(ProxyPostError::into_host_error)
}

async fn post_proxy_json_attempt<H, Req, Res>(
    host: &H,
    endpoint: &AcpHostEndpoint,
    path: &str,
    body: &Req,
    timeout_ms: Option<u64>,
) -> Result<Res, ProxyPostError>
where
    H: Host,
    Req: Serialize,
    Res: DeserializeOwned,
{
    let mut headers = endpoint.headers.clone();
    headers.insert("content-type".to_owned(), "application/json".to_owned());
    let serialized = serde_json::to_string(body)
        .map_err(|err| ProxyPostError::Fatal(HostError::new("encode_error", err.to_string())))?;
    let http_req = HttpRequest {
        method: "POST".to_owned(),
        url: append_url_path(&endpoint.endpoint_url, path),
        headers,
        body: Some(serialized),
        timeout_ms,
    };
    let resp: HttpResponse = call_json(host, services::HTTP, "request", &http_req)
        .await
        .map_err(ProxyPostError::Retryable)?;
    if resp.status == 409 && path == "/v1/update" {
        return Err(ProxyPostError::Fatal(HostError::new(
            "acp_update_busy",
            "CLI is busy. Retry when idle.",
        )));
    }
    if resp.status >= 400 {
        let err = build_proxy_http_error(resp.status, &resp.body);
        if is_retryable_status(resp.status) {
            return Err(ProxyPostError::Retryable(err));
        }
        return Err(ProxyPostError::Fatal(err));
    }
    serde_json::from_str(&resp.body).map_err(|err| {
        ProxyPostError::Fatal(HostError::new(
            "acp_auth_decode",
            format!("Invalid auth response from ACP proxy: {err}"),
        ))
    })
}

pub(crate) fn is_retryable_http_status(status: u16) -> bool {
    (500..=599).contains(&status)
}

fn is_retryable_status(status: u16) -> bool {
    is_retryable_http_status(status)
}

fn build_proxy_http_error(status: u16, body: &str) -> HostError {
    let detail = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| v.get("error").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_else(|| {
            let snippet: String = body.trim().chars().take(120).collect();
            if status == 404 {
                if snippet.is_empty() {
                    "Agent runtime on this host returned HTTP 404 for /v1/auth.".to_owned()
                } else {
                    format!("Agent runtime returned HTTP 404 ({snippet})")
                }
            } else if snippet.is_empty() {
                format!("Agent runtime auth returned HTTP {status}")
            } else {
                format!("Agent runtime auth returned HTTP {status} ({snippet})")
            }
        });
    HostError::new("acp_auth", detail)
}

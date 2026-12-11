use std::collections::BTreeMap;

use nacho_contracts::acp_remote::{
    AcpAuthAttempt, AcpAuthPollReq, AcpAuthSetKeyReq, AcpAuthState, AcpAuthStatus,
    AcpAuthSubmitReq, AcpHarnessAuthReq, AcpHostEndpoint, AcpProxyAuthKeyReq,
    AcpProxyAuthRespondReq, AcpProxyAuthStartReq, AcpProxyAuthStatusReq,
};
use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::services;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::api::{
    append_url_path, emit_updated, filtered_hosts, find_harness, load_config,
    resolve_active_endpoint, sync_provider_preset,
};
use crate::host::{Host, HostError, call_json, encode};
use crate::integrations;
use crate::manifest::{NAMESPACE, STATIC_HOST_ID};
use crate::models;
use crate::store;

const AUTH_CACHE_KEY: &str = "auth_statuses";

type AuthCacheMap = BTreeMap<String, AcpAuthStatus>;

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

pub(crate) async fn auth_status<H: Host>(
    host: &H,
    req: AcpHarnessAuthReq,
) -> Result<Value, HostError> {
    let cfg = load_config(host).await?;
    let harness = find_harness(host, &cfg, &req.harness_id).await?;
    let endpoint = resolve_active_endpoint(host, &cfg, "auth-status").await?;
    if harness
        .auth
        .as_ref()
        .is_some_and(|spec| spec.integration_api.is_some())
    {
        let status =
            integrations::refresh_integrations_for_status(host, &cfg, &endpoint, &harness, false)
                .await?;
        return encode(&status);
    }
    let mut status: AcpAuthStatus = post_proxy_json(
        host,
        &endpoint,
        "/v1/auth/status",
        &AcpProxyAuthStatusReq {
            harness: harness.clone(),
        },
    )
    .await?;
    status.host_id = endpoint.host_id.clone();
    if status.state == AcpAuthState::SignedIn {
        let model_note = sync_discovered_models(host, &endpoint, &harness).await;
        status.detail = Some(format_auth_summary(&harness.label, &status, &model_note));
    } else if status.state == AcpAuthState::SignedOut {
        models::clear_cached_catalog(host, &endpoint.host_id, &harness.id).await;
    }
    save_cached_status(host, &status).await?;
    sync_provider_preset(host, &cfg).await;
    emit_updated(host).await?;
    encode(&status)
}

pub(crate) async fn start_auth<H: Host>(
    host: &H,
    req: AcpHarnessAuthReq,
) -> Result<Value, HostError> {
    let cfg = load_config(host).await?;
    let harness = find_harness(host, &cfg, &req.harness_id).await?;
    let endpoint = resolve_active_endpoint(host, &cfg, "auth-start").await?;
    let mut attempt: AcpAuthAttempt = post_proxy_json(
        host,
        &endpoint,
        "/v1/auth/start",
        &AcpProxyAuthStartReq {
            harness,
            timeout_secs: Some(600),
        },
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
    let endpoint = resolve_active_endpoint(host, &cfg, "auth-poll").await?;
    let path = format!("/v1/auth/{}/poll", req.attempt_id);
    let mut attempt: AcpAuthAttempt = post_proxy_json(host, &endpoint, &path, &json!({})).await?;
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
    let endpoint = resolve_active_endpoint(host, &cfg, "auth-respond").await?;
    let path = format!("/v1/auth/{}/respond", req.attempt_id);
    let mut attempt: AcpAuthAttempt = post_proxy_json(
        host,
        &endpoint,
        &path,
        &AcpProxyAuthRespondReq {
            response: req.response,
        },
    )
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
    let endpoint = resolve_active_endpoint(host, &cfg, "auth-cancel").await?;
    let path = format!("/v1/auth/{}/cancel", req.attempt_id);
    let _: Value = post_proxy_json(host, &endpoint, &path, &json!({})).await?;
    Ok(json!({ "ok": true }))
}

pub(crate) async fn set_auth_key<H: Host>(
    host: &H,
    req: AcpAuthSetKeyReq,
) -> Result<Value, HostError> {
    let cfg = load_config(host).await?;
    let harness = find_harness(host, &cfg, &req.harness_id).await?;
    let endpoint = resolve_active_endpoint(host, &cfg, "auth-key").await?;
    let mut status: AcpAuthStatus = post_proxy_json(
        host,
        &endpoint,
        "/v1/auth/key",
        &AcpProxyAuthKeyReq {
            harness: harness.clone(),
            secret: req.secret,
        },
    )
    .await?;
    status.host_id = endpoint.host_id.clone();
    if status.state == AcpAuthState::SignedIn {
        let model_note = sync_discovered_models(host, &endpoint, &harness).await;
        status.detail = Some(format_auth_summary(&harness.label, &status, &model_note));
    }
    save_cached_status(host, &status).await?;
    notify_host_persist(host, &cfg.active_host_id).await;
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
    let endpoint = resolve_active_endpoint(host, &cfg, "auth-logout").await?;
    let mut status: AcpAuthStatus = post_proxy_json(
        host,
        &endpoint,
        "/v1/auth/logout",
        &AcpProxyAuthStatusReq {
            harness: harness.clone(),
        },
    )
    .await?;
    status.host_id = endpoint.host_id.clone();
    save_cached_status(host, &status).await?;
    models::clear_cached_catalog(host, &endpoint.host_id, &harness.id).await;
    notify_host_persist(host, &cfg.active_host_id).await;
    sync_provider_preset(host, &cfg).await;
    emit_updated(host).await?;
    encode(&status)
}

async fn persist_attempt_success<H: Host>(
    host: &H,
    cfg: &nacho_contracts::acp_remote::AcpRemoteConfig,
    endpoint: &AcpHostEndpoint,
    attempt: &AcpAuthAttempt,
) {
    let mut status = AcpAuthStatus {
        harness_id: attempt.harness_id.clone(),
        host_id: endpoint.host_id.clone(),
        state: AcpAuthState::SignedIn,
        identity: attempt.identity.clone(),
        detail: attempt.detail.clone(),
        checked_at_ms: None,
    };
    if let Ok(harness) = find_harness(host, cfg, &attempt.harness_id).await {
        if harness
            .auth
            .as_ref()
            .is_some_and(|spec| spec.integration_api.is_some())
        {
            let _ = integrations::refresh_integrations_for_status(
                host, cfg, endpoint, &harness, true,
            )
            .await;
            return;
        }
        let model_note = sync_discovered_models(host, endpoint, &harness).await;
        status.detail = Some(format_auth_summary(&harness.label, &status, &model_note));
    }
    let _ = save_cached_status(host, &status).await;
    notify_host_persist(host, &cfg.active_host_id).await;
    sync_provider_preset(host, cfg).await;
    let _ = emit_updated(host).await;
}

pub(crate) async fn sync_discovered_models<H: Host>(
    host: &H,
    endpoint: &AcpHostEndpoint,
    harness: &nacho_contracts::acp_remote::AcpHarnessProfile,
) -> Result<usize, String> {
    match models::fetch_and_cache(host, endpoint, harness).await {
        Ok(cat) => Ok(cat.models.len()),
        Err(err) => Err(err.message),
    }
}

fn format_auth_summary(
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

pub(crate) async fn notify_host_persist<H: Host>(host: &H, host_id: &str) {
    if host_id == STATIC_HOST_ID {
        return;
    }
    let Ok(hosts) = filtered_hosts(host).await else {
        return;
    };
    if let Some(desc) = hosts.get(host_id) {
        let _ = host.call(&desc.service, "persist_auth", Value::Null).await;
    }
}

pub(crate) async fn post_proxy_json<H, Req, Res>(
    host: &H,
    endpoint: &AcpHostEndpoint,
    path: &str,
    body: &Req,
) -> Result<Res, HostError>
where
    H: Host,
    Req: Serialize,
    Res: DeserializeOwned,
{
    let mut headers = endpoint.headers.clone();
    headers.insert("content-type".to_owned(), "application/json".to_owned());
    let serialized = serde_json::to_string(body)
        .map_err(|err| HostError::new("encode_error", err.to_string()))?;
    let http_req = HttpRequest {
        method: "POST".to_owned(),
        url: append_url_path(&endpoint.endpoint_url, path),
        headers,
        body: Some(serialized),
    };
    let resp: HttpResponse = call_json(host, services::HTTP, "request", &http_req).await?;
    if resp.status >= 400 {
        let detail = serde_json::from_str::<Value>(&resp.body)
            .ok()
            .and_then(|v| v.get("error").and_then(Value::as_str).map(str::to_owned))
            .unwrap_or_else(|| {
                let snippet: String = resp.body.trim().chars().take(120).collect();
                if resp.status == 404 {
                    if snippet.is_empty() {
                        "Agent runtime on this host returned HTTP 404 for /v1/auth.".to_owned()
                    } else {
                        format!("Agent runtime returned HTTP 404 ({snippet})")
                    }
                } else if snippet.is_empty() {
                    format!("Agent runtime auth returned HTTP {}", resp.status)
                } else {
                    format!("Agent runtime auth returned HTTP {} ({snippet})", resp.status)
                }
            });
        return Err(HostError::new("acp_auth", detail));
    }
    serde_json::from_str(&resp.body).map_err(|err| {
        HostError::new(
            "acp_auth_decode",
            format!("Invalid auth response from ACP proxy: {err}"),
        )
    })
}

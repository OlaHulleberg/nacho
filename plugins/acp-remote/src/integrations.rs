use std::collections::BTreeMap;

use nacho_contracts::acp_remote::{
    AcpAuthAttempt, AcpAuthState, AcpAuthStatus, AcpConnectIntegrationKeyReq,
    AcpDisconnectIntegrationReq, AcpHarnessAuthReq, AcpHarnessIntegrations, AcpHarnessProfile,
    AcpHostEndpoint, AcpIntegrationInfo, AcpProxyInstallReq, AcpProxyIntegrationDisconnectReq,
    AcpProxyIntegrationKeyReq, AcpProxyIntegrationOAuthReq, AcpProxyIntegrationsListReq,
    AcpRemoteConfig, AcpStartIntegrationOAuthReq,
};
use serde_json::Value;

use crate::api::{emit_updated, find_harness, load_config, sync_provider_preset};
use crate::auth::{
    PROXY_INSTALL_TIMEOUT_MS, ProxyCall, proxy_timeout, load_cached_status,
    post_proxy_json_on_endpoint, post_proxy_json_with_retry, resolve_signed_in_model_note,
    save_cached_status,
};
use crate::host::{Host, HostError, encode};
use crate::manifest::NAMESPACE;
use crate::models;
use crate::store;
use crate::updates;

const INTEGRATIONS_CACHE_KEY: &str = "harness_integrations";

type IntegrationsCacheMap = BTreeMap<String, AcpHarnessIntegrations>;

fn cache_key(host_id: &str, harness_id: &str) -> String {
    format!("{host_id}:{harness_id}")
}

pub(crate) async fn load_cached_integrations<H: Host>(
    host: &H,
    host_id: &str,
) -> Vec<AcpHarnessIntegrations> {
    let map: IntegrationsCacheMap = store::get(host, NAMESPACE, INTEGRATIONS_CACHE_KEY)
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

async fn save_cached_integrations<H: Host>(
    host: &H,
    item: &AcpHarnessIntegrations,
) -> Result<(), HostError> {
    let mut map: IntegrationsCacheMap = store::get(host, NAMESPACE, INTEGRATIONS_CACHE_KEY)
        .await?
        .unwrap_or_default();
    map.insert(cache_key(&item.host_id, &item.harness_id), item.clone());
    store::put(host, NAMESPACE, INTEGRATIONS_CACHE_KEY, &map).await
}

pub(crate) async fn save_cached_integrations_batch<H: Host>(
    host: &H,
    items: &[AcpHarnessIntegrations],
) -> Result<(), HostError> {
    if items.is_empty() {
        return Ok(());
    }
    let mut map: IntegrationsCacheMap = store::get(host, NAMESPACE, INTEGRATIONS_CACHE_KEY)
        .await?
        .unwrap_or_default();
    for item in items {
        map.insert(cache_key(&item.host_id, &item.harness_id), item.clone());
    }
    store::put(host, NAMESPACE, INTEGRATIONS_CACHE_KEY, &map).await
}

pub(crate) async fn probe_integrations_on_endpoint<H: Host>(
    host: &H,
    endpoint: &AcpHostEndpoint,
    harness: &AcpHarnessProfile,
) -> Result<AcpHarnessIntegrations, HostError> {
    let body = AcpProxyIntegrationsListReq {
        harness: harness.clone(),
    };
    let mut res: AcpHarnessIntegrations = post_proxy_json_on_endpoint(
        host,
        endpoint,
        "/v1/integrations/list",
        &body,
        Some(proxy_timeout(harness)),
    )
    .await?;
    res.host_id = endpoint.host_id.clone();
    if res.checked_at_ms.is_none() {
        res.checked_at_ms = Some(updates::now_epoch_ms());
    }
    Ok(res)
}

struct SyncTarget<'a> {
    cfg: &'a AcpRemoteConfig,
    endpoint: &'a AcpHostEndpoint,
    harness: &'a AcpHarnessProfile,
    clear_stale: bool,
}

pub(crate) async fn install_harness<H: Host>(
    host: &H,
    req: AcpHarnessAuthReq,
) -> Result<Value, HostError> {
    let cfg = load_config(host).await?;
    let harness = find_harness(host, &cfg, &req.harness_id).await?;
    let body = AcpProxyInstallReq {
        harness: harness.clone(),
    };
    let (endpoint, mut res): (AcpHostEndpoint, AcpHarnessIntegrations) = post_proxy_json_with_retry(
        host,
        &cfg,
        ProxyCall::new("/v1/install", &body)
            .with_timeout(PROXY_INSTALL_TIMEOUT_MS),
    )
    .await?;
    res.host_id = endpoint.host_id.clone();
    let target = SyncTarget {
        cfg: &cfg,
        endpoint: &endpoint,
        harness: &harness,
        clear_stale: true,
    };
    finalize_integrations_update(host, &target, &mut res).await?;
    updates::maybe_schedule_piggyback(host, &endpoint, Some(&harness.id)).await;
    encode(&res)
}

pub(crate) async fn list_integrations<H: Host>(
    host: &H,
    req: AcpHarnessAuthReq,
) -> Result<Value, HostError> {
    let cfg = load_config(host).await?;
    let harness = find_harness(host, &cfg, &req.harness_id).await?;
    let (res, _) = fetch_and_sync_integrations(host, &cfg, &harness, false).await?;
    encode(&res)
}

pub(crate) async fn connect_integration_key<H: Host>(
    host: &H,
    req: AcpConnectIntegrationKeyReq,
) -> Result<Value, HostError> {
    let cfg = load_config(host).await?;
    let harness = find_harness(host, &cfg, &req.harness_id).await?;
    let body = AcpProxyIntegrationKeyReq {
        harness: harness.clone(),
        integration_id: req.integration_id,
        key: req.key,
        answers: req.answers,
    };
    let (endpoint, mut res): (AcpHostEndpoint, AcpHarnessIntegrations) = post_proxy_json_with_retry(
        host,
        &cfg,
        ProxyCall::new("/v1/integrations/connect/key", &body).with_timeout(proxy_timeout(&body.harness)),
    )
    .await?;
    res.host_id = endpoint.host_id.clone();
    let target = SyncTarget {
        cfg: &cfg,
        endpoint: &endpoint,
        harness: &harness,
        clear_stale: true,
    };
    finalize_integrations_update(host, &target, &mut res).await?;
    updates::maybe_schedule_piggyback(host, &endpoint, Some(&harness.id)).await;
    encode(&res)
}

pub(crate) async fn start_integration_oauth<H: Host>(
    host: &H,
    req: AcpStartIntegrationOAuthReq,
) -> Result<Value, HostError> {
    let cfg = load_config(host).await?;
    let harness = find_harness(host, &cfg, &req.harness_id).await?;
    let body = AcpProxyIntegrationOAuthReq {
        harness,
        integration_id: req.integration_id,
        method_id: req.method_id,
        answers: req.answers,
        timeout_secs: Some(600),
    };
    let (endpoint, mut attempt): (AcpHostEndpoint, AcpAuthAttempt) = post_proxy_json_with_retry(
        host,
        &cfg,
        ProxyCall::new("/v1/integrations/connect/oauth", &body).with_timeout(proxy_timeout(&body.harness)),
    )
    .await?;
    attempt.host_id = endpoint.host_id;
    encode(&attempt)
}

pub(crate) async fn disconnect_integration<H: Host>(
    host: &H,
    req: AcpDisconnectIntegrationReq,
) -> Result<Value, HostError> {
    let cfg = load_config(host).await?;
    let harness = find_harness(host, &cfg, &req.harness_id).await?;
    let body = AcpProxyIntegrationDisconnectReq {
        harness: harness.clone(),
        credential_id: req.credential_id,
    };
    let (endpoint, mut res): (AcpHostEndpoint, AcpHarnessIntegrations) = post_proxy_json_with_retry(
        host,
        &cfg,
        ProxyCall::new("/v1/integrations/disconnect", &body).with_timeout(proxy_timeout(&body.harness)),
    )
    .await?;
    res.host_id = endpoint.host_id.clone();
    let target = SyncTarget {
        cfg: &cfg,
        endpoint: &endpoint,
        harness: &harness,
        clear_stale: true,
    };
    finalize_integrations_update(host, &target, &mut res).await?;
    updates::maybe_schedule_piggyback(host, &endpoint, Some(&harness.id)).await;
    encode(&res)
}

pub(crate) async fn refresh_integrations_for_status<H: Host>(
    host: &H,
    cfg: &AcpRemoteConfig,
    harness: &AcpHarnessProfile,
    clear_stale: bool,
) -> Result<AcpAuthStatus, HostError> {
    let (_, status) = fetch_and_sync_integrations(host, cfg, harness, clear_stale).await?;
    Ok(status)
}

async fn fetch_and_sync_integrations<H: Host>(
    host: &H,
    cfg: &AcpRemoteConfig,
    harness: &AcpHarnessProfile,
    clear_stale: bool,
) -> Result<(AcpHarnessIntegrations, AcpAuthStatus), HostError> {
    let body = AcpProxyIntegrationsListReq {
        harness: harness.clone(),
    };
    let (endpoint, mut res): (AcpHostEndpoint, AcpHarnessIntegrations) = post_proxy_json_with_retry(
        host,
        cfg,
        ProxyCall::new("/v1/integrations/list", &body).with_timeout(proxy_timeout(&body.harness)),
    )
    .await?;
    res.host_id = endpoint.host_id.clone();
    let target = SyncTarget {
        cfg,
        endpoint: &endpoint,
        harness,
        clear_stale,
    };
    let status = finalize_integrations_update(host, &target, &mut res).await?;
    Ok((res, status))
}

async fn finalize_integrations_update<H: Host>(
    host: &H,
    target: &SyncTarget<'_>,
    res: &mut AcpHarnessIntegrations,
) -> Result<AcpAuthStatus, HostError> {
    let model_note = if res.installed {
        let was_signed_in = load_cached_status(host, &target.endpoint.host_id, &target.harness.id)
            .await
            .is_some_and(|prev| prev.state == AcpAuthState::SignedIn);
        let clear_stale = target.clear_stale || !was_signed_in;
        Some(
            resolve_signed_in_model_note(host, target.endpoint, target.harness, clear_stale).await,
        )
    } else {
        models::clear_cached_catalog(host, &target.endpoint.host_id, &target.harness.id).await;
        None
    };
    let status = derive_auth_status(target.harness, res, model_note.as_ref());
    save_cached_integrations(host, res).await?;
    save_cached_status(host, &status).await?;
    sync_provider_preset(host, target.cfg).await;
    emit_updated(host).await?;
    Ok(status)
}

pub(crate) fn derive_auth_status(
    harness: &AcpHarnessProfile,
    res: &AcpHarnessIntegrations,
    model_note: Option<&Result<usize, String>>,
) -> AcpAuthStatus {
    if !res.installed {
        let detail = res.detail.as_deref().unwrap_or("Not installed");
        return make_status(harness, res, AcpAuthState::SignedOut, None, detail);
    }
    if let Some(identity) = summarize_connected_names(&res.integrations) {
        let detail = match model_note {
            Some(Ok(n)) if *n > 0 => format!("{}: {identity} · {n} models", harness.label),
            Some(Err(err)) => format!("{}: {identity} · {err}", harness.label),
            _ => format!("{}: {identity}", harness.label),
        };
        return make_status(harness, res, AcpAuthState::SignedIn, Some(identity), &detail);
    }
    let model_count = model_note.and_then(|r| r.as_ref().ok().copied()).unwrap_or(0);
    let (state, detail) = if model_count > 0 {
        (
            AcpAuthState::SignedIn,
            format!(
                "Installed · {model_count} models · {} providers available",
                res.integrations.len()
            ),
        )
    } else {
        (
            AcpAuthState::SignedOut,
            format!("Installed · {} providers available", res.integrations.len()),
        )
    };
    make_status(harness, res, state, None, &detail)
}

fn make_status(
    harness: &AcpHarnessProfile,
    res: &AcpHarnessIntegrations,
    state: AcpAuthState,
    identity: Option<String>,
    detail: &str,
) -> AcpAuthStatus {
    AcpAuthStatus {
        harness_id: harness.id.clone(),
        host_id: res.host_id.clone(),
        state,
        identity,
        detail: Some(detail.to_owned()),
        checked_at_ms: res.checked_at_ms.or_else(|| Some(updates::now_epoch_ms())),
    }
}

fn summarize_connected_names(list: &[AcpIntegrationInfo]) -> Option<String> {
    let names: Vec<&str> = list
        .iter()
        .filter(|i| !i.connections.is_empty())
        .map(|i| i.name.as_str())
        .collect();
    match names.len() {
        0 => None,
        1 => Some(names[0].to_owned()),
        2 => Some(format!("{}, {}", names[0], names[1])),
        n => Some(format!("{n} providers")),
    }
}

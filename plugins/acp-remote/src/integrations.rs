use std::collections::BTreeMap;

use nacho_contracts::acp_remote::{
    AcpAuthAttempt, AcpAuthState, AcpAuthStatus, AcpConnectIntegrationKeyReq,
    AcpDisconnectIntegrationReq, AcpHarnessAuthReq, AcpHarnessIntegrations, AcpHarnessProfile,
    AcpHostEndpoint, AcpIntegrationInfo, AcpProxyInstallReq, AcpProxyIntegrationDisconnectReq,
    AcpProxyIntegrationKeyReq, AcpProxyIntegrationOAuthReq, AcpProxyIntegrationsListReq,
    AcpRemoteConfig, AcpStartIntegrationOAuthReq,
};
use serde_json::Value;

use crate::api::{
    emit_updated, find_harness, load_config, resolve_active_endpoint, sync_provider_preset,
};
use crate::auth::{
    notify_host_persist, post_proxy_json, save_cached_status, sync_discovered_models,
};
use crate::host::{Host, HostError, encode};
use crate::manifest::NAMESPACE;
use crate::models;
use crate::store;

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

struct SyncTarget<'a> {
    cfg: &'a AcpRemoteConfig,
    endpoint: &'a AcpHostEndpoint,
    harness: &'a AcpHarnessProfile,
    persist_host: bool,
}

pub(crate) async fn install_harness<H: Host>(
    host: &H,
    req: AcpHarnessAuthReq,
) -> Result<Value, HostError> {
    let cfg = load_config(host).await?;
    let harness = find_harness(host, &cfg, &req.harness_id).await?;
    let endpoint = resolve_active_endpoint(host, &cfg, "harness-install").await?;
    let mut res: AcpHarnessIntegrations = post_proxy_json(
        host,
        &endpoint,
        "/v1/install",
        &AcpProxyInstallReq {
            harness: harness.clone(),
        },
    )
    .await?;
    res.host_id = endpoint.host_id.clone();
    let target = SyncTarget {
        cfg: &cfg,
        endpoint: &endpoint,
        harness: &harness,
        persist_host: true,
    };
    finalize_integrations_update(host, &target, &mut res).await?;
    encode(&res)
}

pub(crate) async fn list_integrations<H: Host>(
    host: &H,
    req: AcpHarnessAuthReq,
) -> Result<Value, HostError> {
    let cfg = load_config(host).await?;
    let harness = find_harness(host, &cfg, &req.harness_id).await?;
    let endpoint = resolve_active_endpoint(host, &cfg, "integrations-list").await?;
    let target = SyncTarget {
        cfg: &cfg,
        endpoint: &endpoint,
        harness: &harness,
        persist_host: false,
    };
    let (res, _) = fetch_and_sync_integrations(host, &target).await?;
    encode(&res)
}

pub(crate) async fn connect_integration_key<H: Host>(
    host: &H,
    req: AcpConnectIntegrationKeyReq,
) -> Result<Value, HostError> {
    let cfg = load_config(host).await?;
    let harness = find_harness(host, &cfg, &req.harness_id).await?;
    let endpoint = resolve_active_endpoint(host, &cfg, "integrations-key").await?;
    let mut res: AcpHarnessIntegrations = post_proxy_json(
        host,
        &endpoint,
        "/v1/integrations/connect/key",
        &AcpProxyIntegrationKeyReq {
            harness: harness.clone(),
            integration_id: req.integration_id,
            key: req.key,
            answers: req.answers,
        },
    )
    .await?;
    res.host_id = endpoint.host_id.clone();
    let target = SyncTarget {
        cfg: &cfg,
        endpoint: &endpoint,
        harness: &harness,
        persist_host: true,
    };
    finalize_integrations_update(host, &target, &mut res).await?;
    encode(&res)
}

pub(crate) async fn start_integration_oauth<H: Host>(
    host: &H,
    req: AcpStartIntegrationOAuthReq,
) -> Result<Value, HostError> {
    let cfg = load_config(host).await?;
    let harness = find_harness(host, &cfg, &req.harness_id).await?;
    let endpoint = resolve_active_endpoint(host, &cfg, "integrations-oauth").await?;
    let mut attempt: AcpAuthAttempt = post_proxy_json(
        host,
        &endpoint,
        "/v1/integrations/connect/oauth",
        &AcpProxyIntegrationOAuthReq {
            harness,
            integration_id: req.integration_id,
            method_id: req.method_id,
            answers: req.answers,
            timeout_secs: Some(600),
        },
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
    let endpoint = resolve_active_endpoint(host, &cfg, "integrations-disconnect").await?;
    let mut res: AcpHarnessIntegrations = post_proxy_json(
        host,
        &endpoint,
        "/v1/integrations/disconnect",
        &AcpProxyIntegrationDisconnectReq {
            harness: harness.clone(),
            credential_id: req.credential_id,
        },
    )
    .await?;
    res.host_id = endpoint.host_id.clone();
    let target = SyncTarget {
        cfg: &cfg,
        endpoint: &endpoint,
        harness: &harness,
        persist_host: true,
    };
    finalize_integrations_update(host, &target, &mut res).await?;
    encode(&res)
}

pub(crate) async fn refresh_integrations_for_status<H: Host>(
    host: &H,
    cfg: &AcpRemoteConfig,
    endpoint: &AcpHostEndpoint,
    harness: &AcpHarnessProfile,
    persist_host: bool,
) -> Result<AcpAuthStatus, HostError> {
    let target = SyncTarget {
        cfg,
        endpoint,
        harness,
        persist_host,
    };
    let (_, status) = fetch_and_sync_integrations(host, &target).await?;
    Ok(status)
}

async fn fetch_and_sync_integrations<H: Host>(
    host: &H,
    target: &SyncTarget<'_>,
) -> Result<(AcpHarnessIntegrations, AcpAuthStatus), HostError> {
    let mut res: AcpHarnessIntegrations = post_proxy_json(
        host,
        target.endpoint,
        "/v1/integrations/list",
        &AcpProxyIntegrationsListReq {
            harness: target.harness.clone(),
        },
    )
    .await?;
    res.host_id = target.endpoint.host_id.clone();
    let status = finalize_integrations_update(host, target, &mut res).await?;
    Ok((res, status))
}

async fn finalize_integrations_update<H: Host>(
    host: &H,
    target: &SyncTarget<'_>,
    res: &mut AcpHarnessIntegrations,
) -> Result<AcpAuthStatus, HostError> {
    let model_note = if res.installed {
        Some(sync_discovered_models(host, target.endpoint, target.harness).await)
    } else {
        models::clear_cached_catalog(host, &target.endpoint.host_id, &target.harness.id).await;
        None
    };
    let status = derive_auth_status(target.harness, res, model_note.as_ref());
    save_cached_integrations(host, res).await?;
    save_cached_status(host, &status).await?;
    if target.persist_host {
        notify_host_persist(host, &target.cfg.active_host_id).await;
    }
    sync_provider_preset(host, target.cfg).await;
    emit_updated(host).await?;
    Ok(status)
}

fn derive_auth_status(
    harness: &AcpHarnessProfile,
    res: &AcpHarnessIntegrations,
    model_note: Option<&Result<usize, String>>,
) -> AcpAuthStatus {
    if !res.installed {
        return make_status(harness, res, AcpAuthState::SignedOut, None, "Not installed");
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
        checked_at_ms: res.checked_at_ms,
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

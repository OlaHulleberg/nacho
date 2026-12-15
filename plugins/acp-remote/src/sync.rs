use std::collections::BTreeMap;

use nacho_contracts::acp_remote::{
    AcpAuthState, AcpAuthStatus, AcpHarnessIntegrations, AcpHarnessProfile, AcpHostEndpoint,
};
use nacho_contracts::services;
use nacho_contracts::timer::ScheduleTimerReq;
use serde_json::{Value, json};

use crate::api::{
    effective_harnesses, emit_updated, is_host_configured, load_config, sync_provider_preset,
};
use crate::auth;
use crate::host::{Host, HostError, call_void, join_all, join2};
use crate::integrations;
use crate::manifest::{AUTO_VERSION_CHECK_TOPIC, ID, NAMESPACE};
use crate::models;
use crate::store;
use crate::updates;

pub(crate) const AUTH_STALE_MS: u64 = 600_000;
const SYNC_COOLDOWN_MS: u64 = 60_000;
const SYNC_DELAY_MS: u64 = 50;
const SYNC_LAST_KEY: &str = "sync_stale_last_ms";

type SyncLastMap = BTreeMap<String, u64>;

pub(crate) fn auth_entry_is_stale(entry: Option<&AcpAuthStatus>, now_ms: u64) -> bool {
    let Some(st) = entry else {
        return true;
    };
    let Some(checked) = st.checked_at_ms else {
        return true;
    };
    now_ms.saturating_sub(checked) >= AUTH_STALE_MS
}

pub(crate) async fn has_stale_auth<H: Host>(
    host: &H,
    host_id: &str,
    harnesses: &[AcpHarnessProfile],
    now_ms: u64,
) -> bool {
    let cached = load_auth_by_harness(host, host_id).await;
    harnesses
        .iter()
        .filter(|h| h.enabled && h.auth.is_some())
        .any(|h| auth_entry_is_stale(cached.get(&h.id), now_ms))
}

pub(crate) async fn sync_stale_status_rpc<H: Host>(
    host: &H,
    input: Value,
) -> Result<Value, HostError> {
    let force = input.get("force").and_then(Value::as_bool).unwrap_or(false);
    let cfg = load_config(host).await?;
    let harnesses = effective_harnesses(host, &cfg).await?;
    let now = updates::now_epoch_ms();
    let (stale_auth, stale_versions) =
        collect_stale_targets(host, &cfg.active_host_id, &harnesses, now, force).await;
    let is_stale = !stale_auth.is_empty() || !stale_versions.is_empty();
    if !force && !is_stale {
        return Ok(json!({ "scheduled": false, "stale": false }));
    }
    let mut last_map = load_sync_last_map(host).await;
    if !force
        && let Some(last) = last_map.get(&cfg.active_host_id).copied()
        && last > 0
        && now.saturating_sub(last) < SYNC_COOLDOWN_MS
    {
        return Ok(json!({ "scheduled": false, "stale": true, "deduped": true }));
    }
    last_map.insert(cfg.active_host_id.clone(), now);
    let _ = store::put(host, NAMESPACE, SYNC_LAST_KEY, &last_map).await;
    let req = ScheduleTimerReq {
        timer_id: Some(format!("nacho.acp-remote.sync-stale-{}", cfg.active_host_id)),
        delay_ms: SYNC_DELAY_MS,
        topic: AUTO_VERSION_CHECK_TOPIC.to_owned(),
        payload: json!({ "mode": "stale_status", "force": force }),
        owner_plugin_id: ID.to_owned(),
    };
    let _ = call_void(host, services::TIMER, "schedule", &req).await;
    Ok(json!({ "scheduled": true, "stale": is_stale }))
}

pub(crate) async fn handle_auto_check_event<H: Host>(
    host: &H,
    payload: Value,
) -> Result<(), HostError> {
    let opportunistic = payload.get("opportunistic").and_then(Value::as_bool) == Some(true);
    let force = payload.get("force").and_then(Value::as_bool) == Some(true);
    let cfg = load_config(host).await?;
    let harnesses = effective_harnesses(host, &cfg).await?;
    let Some(endpoint) = updates::resolve_warm_endpoint_no_wake(host, &cfg).await else {
        if !opportunistic && is_host_configured(host, &cfg).await {
            updates::refresh_upstream_latest_for_config(host, &cfg, &harnesses).await?;
        }
        return Ok(());
    };
    let now = updates::now_epoch_ms();
    let (stale_auth, stale_versions) =
        collect_stale_targets(host, &endpoint.host_id, &harnesses, now, force).await;
    if stale_auth.is_empty() && stale_versions.is_empty() {
        return Ok(());
    }
    let (auth_changed, versions_changed) = join2(
        refresh_stale_auth_parallel(host, &endpoint, &stale_auth),
        updates::refresh_warm_versions_for_harnesses(host, &endpoint, &stale_versions, force),
    )
    .await;
    if auth_changed {
        sync_provider_preset(host, &cfg).await;
    }
    if auth_changed || versions_changed {
        let _ = emit_updated(host).await;
    }
    Ok(())
}

async fn collect_stale_targets<H: Host>(
    host: &H,
    host_id: &str,
    harnesses: &[AcpHarnessProfile],
    now_ms: u64,
    force: bool,
) -> (Vec<AcpHarnessProfile>, Vec<AcpHarnessProfile>) {
    let cached_auth = load_auth_by_harness(host, host_id).await;
    let cached_versions = load_versions_by_harness(host, host_id).await;
    let stale_auth = harnesses
        .iter()
        .filter(|h| h.enabled && h.auth.is_some())
        .filter(|h| force || auth_entry_is_stale(cached_auth.get(&h.id), now_ms))
        .cloned()
        .collect();
    let stale_versions = harnesses
        .iter()
        .filter(|h| h.enabled && h.update.is_some())
        .filter(|h| force || updates::version_entry_is_stale(cached_versions.get(&h.id), now_ms))
        .cloned()
        .collect();
    (stale_auth, stale_versions)
}

enum AuthProbeOutcome {
    Standard {
        harness: AcpHarnessProfile,
        status: AcpAuthStatus,
    },
    MultiProvider {
        harness: AcpHarnessProfile,
        integrations: AcpHarnessIntegrations,
    },
}

struct AuthFinalizeCtx<'a> {
    endpoint: &'a AcpHostEndpoint,
    prev_auth: &'a BTreeMap<String, AcpAuthStatus>,
    cached_catalogs: &'a BTreeMap<String, nacho_contracts::acp_remote::AcpDiscoveredCatalog>,
}

async fn refresh_stale_auth_parallel<H: Host>(
    host: &H,
    endpoint: &AcpHostEndpoint,
    harnesses: &[AcpHarnessProfile],
) -> bool {
    if harnesses.is_empty() {
        return false;
    }
    let prev_auth = load_auth_by_harness(host, &endpoint.host_id).await;
    let cached_catalogs = models::load_cached_for_host(host, &endpoint.host_id).await;
    let ctx = AuthFinalizeCtx {
        endpoint,
        prev_auth: &prev_auth,
        cached_catalogs: &cached_catalogs,
    };
    let futures: Vec<_> = harnesses
        .iter()
        .map(|h| probe_single_harness_auth(host, endpoint, h))
        .collect();
    let probed = join_all(futures).await;
    let mut next_statuses = Vec::new();
    let mut next_integrations = Vec::new();
    for item in probed.into_iter().flatten() {
        match item {
            AuthProbeOutcome::Standard {
                harness,
                mut status,
            } => {
                finalize_standard_probe(host, &ctx, &harness, &mut status).await;
                next_statuses.push(status);
            }
            AuthProbeOutcome::MultiProvider {
                harness,
                integrations: res,
            } => {
                let status = finalize_multi_probe(host, &ctx, &harness, &res).await;
                next_integrations.push(res);
                next_statuses.push(status);
            }
        }
    }
    let _ = integrations::save_cached_integrations_batch(host, &next_integrations).await;
    let _ = auth::save_cached_statuses_batch(host, &next_statuses).await;
    !next_statuses.is_empty()
}

async fn probe_single_harness_auth<H: Host>(
    host: &H,
    endpoint: &AcpHostEndpoint,
    harness: &AcpHarnessProfile,
) -> Option<AuthProbeOutcome> {
    let is_multi = harness
        .auth
        .as_ref()
        .is_some_and(|spec| spec.integration_api.is_some());
    if is_multi {
        let res = integrations::probe_integrations_on_endpoint(host, endpoint, harness)
            .await
            .ok()?;
        return Some(AuthProbeOutcome::MultiProvider {
            harness: harness.clone(),
            integrations: res,
        });
    }
    let status = auth::probe_status_on_endpoint(host, endpoint, harness)
        .await
        .ok()?;
    Some(AuthProbeOutcome::Standard {
        harness: harness.clone(),
        status,
    })
}

async fn finalize_standard_probe<H: Host>(
    host: &H,
    ctx: &AuthFinalizeCtx<'_>,
    harness: &AcpHarnessProfile,
    status: &mut AcpAuthStatus,
) {
    let was_signed_in = ctx
        .prev_auth
        .get(&harness.id)
        .is_some_and(|prev| prev.state == AcpAuthState::SignedIn);
    if status.state == AcpAuthState::SignedIn {
        let has_catalog = ctx
            .cached_catalogs
            .get(&harness.id)
            .is_some_and(|cat| !cat.models.is_empty());
        let model_note = if !was_signed_in || !has_catalog {
            auth::refresh_models_on_sign_in(host, ctx.endpoint, harness, !was_signed_in).await
        } else {
            Ok(ctx
                .cached_catalogs
                .get(&harness.id)
                .map_or(0, |cat| cat.models.len()))
        };
        status.detail = Some(auth::format_auth_summary(&harness.label, status, &model_note));
    } else if status.state == AcpAuthState::SignedOut {
        models::clear_cached_catalog(host, &ctx.endpoint.host_id, &harness.id).await;
    }
}

async fn finalize_multi_probe<H: Host>(
    host: &H,
    ctx: &AuthFinalizeCtx<'_>,
    harness: &AcpHarnessProfile,
    res: &AcpHarnessIntegrations,
) -> AcpAuthStatus {
    let model_note = if res.installed {
        let existing = ctx
            .cached_catalogs
            .get(&harness.id)
            .filter(|cat| !cat.models.is_empty());
        if let Some(cat) = existing {
            Some(Ok(cat.models.len()))
        } else {
            Some(auth::refresh_models_on_sign_in(host, ctx.endpoint, harness, false).await)
        }
    } else {
        models::clear_cached_catalog(host, &ctx.endpoint.host_id, &harness.id).await;
        None
    };
    integrations::derive_auth_status(harness, res, model_note.as_ref())
}

async fn load_auth_by_harness<H: Host>(host: &H, host_id: &str) -> BTreeMap<String, AcpAuthStatus> {
    auth::load_cached_statuses(host, host_id)
        .await
        .into_iter()
        .map(|st| (st.harness_id.clone(), st))
        .collect()
}

async fn load_versions_by_harness<H: Host>(
    host: &H,
    host_id: &str,
) -> BTreeMap<String, nacho_contracts::acp_remote::AcpHarnessVersionStatus> {
    updates::load_version_statuses(host, host_id)
        .await
        .into_iter()
        .map(|st| (st.harness_id.clone(), st))
        .collect()
}

async fn load_sync_last_map<H: Host>(host: &H) -> SyncLastMap {
    store::get(host, NAMESPACE, SYNC_LAST_KEY)
        .await
        .ok()
        .flatten()
        .unwrap_or_default()
}

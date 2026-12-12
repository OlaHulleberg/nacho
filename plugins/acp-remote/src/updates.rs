use std::collections::BTreeMap;

use nacho_contracts::acp_remote::{
    AcpCheckVersionsReq, AcpDismissUpdateReq, AcpHarnessProfile, AcpHarnessVersionStatus,
    AcpHostEndpoint, AcpLatestVersionSource, AcpProxyInstalledVersion, AcpProxyUpdateReq,
    AcpProxyUpdateRes, AcpProxyVersionsCheckReq, AcpProxyVersionsCheckRes, AcpRemoteConfig,
    AcpUpdatePhase,
};
use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::services;
use nacho_contracts::timer::ScheduleTimerReq;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::api::{
    append_url_path, effective_harnesses, emit_updated, filtered_hosts, find_harness, load_config,
    sync_provider_preset,
};
use crate::auth::{
    PROXY_INSTALL_TIMEOUT_MS, PROXY_JSON_TIMEOUT_MS, ProxyCall, notify_host_persist,
    post_proxy_json_with_retry, refresh_models_on_sign_in,
};
use crate::host::{Host, HostError, call_json, call_void, decode, encode};
use crate::manifest::{
    AUTO_VERSION_CHECK_TOPIC, CLEAR_UPDATE_NOTICE_TOPIC, ID, NAMESPACE, STATIC_HOST_ID,
};
use crate::semver::{extract_semver, is_newer};
use crate::store;

const VERSION_STATUSES_KEY: &str = "version_statuses";
const LATEST_VERSIONS_KEY: &str = "latest_versions";
const DISMISSED_UPDATES_KEY: &str = "dismissed_updates";
const LATEST_HIT_TTL_MS: u64 = 3_600_000;
const LATEST_MISS_TTL_MS: u64 = 300_000;
const HOST_CHECK_STALE_MS: u64 = 21_600_000;
const STARTUP_CHECK_DELAY_MS: u64 = 6_000;
const CLEAR_NOTICE_DELAY_MS: u64 = 6_000;
const PIGGYBACK_DELAY_MS: u64 = 100;
const UPSTREAM_TIMEOUT_MS: u64 = 10_000;

type StatusMap = BTreeMap<String, AcpHarnessVersionStatus>;
type LatestMap = BTreeMap<String, CachedLatestVersion>;
type DismissedMap = BTreeMap<String, String>;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct CachedLatestVersion {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    version: Option<String>,
    #[serde(default)]
    fetched_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_known: Option<String>,
}

fn cache_key(host_id: &str, harness_id: &str) -> String {
    format!("{host_id}:{harness_id}")
}

pub(crate) async fn load_version_statuses<H: Host>(
    host: &H,
    host_id: &str,
) -> Vec<AcpHarnessVersionStatus> {
    let map = load_status_map(host).await;
    let prefix = format!("{host_id}:");
    map.into_iter()
        .filter(|(k, _)| k.starts_with(&prefix))
        .map(|(_, v)| v)
        .collect()
}

pub(crate) async fn load_dismissed_for_host<H: Host>(
    host: &H,
    host_id: &str,
) -> BTreeMap<String, String> {
    let map = load_dismissed_map(host).await;
    let prefix = format!("{host_id}:");
    map.into_iter()
        .filter_map(|(k, v)| k.strip_prefix(&prefix).map(|h| (h.to_owned(), v)))
        .collect()
}

pub(crate) async fn schedule_startup_check<H: Host>(host: &H) {
    let req = ScheduleTimerReq {
        timer_id: Some("nacho.acp-remote.auto-version-check".to_owned()),
        delay_ms: STARTUP_CHECK_DELAY_MS,
        topic: AUTO_VERSION_CHECK_TOPIC.to_owned(),
        payload: json!({}),
        owner_plugin_id: ID.to_owned(),
    };
    let _ = call_void(host, services::TIMER, "schedule", &req).await;
}

pub(crate) async fn schedule_clear_notice<H: Host>(host: &H) {
    let req = ScheduleTimerReq {
        timer_id: Some("nacho.acp-remote.clear-update-notice".to_owned()),
        delay_ms: CLEAR_NOTICE_DELAY_MS,
        topic: CLEAR_UPDATE_NOTICE_TOPIC.to_owned(),
        payload: json!({}),
        owner_plugin_id: ID.to_owned(),
    };
    let _ = call_void(host, services::TIMER, "schedule", &req).await;
}

pub(crate) async fn maybe_schedule_piggyback<H: Host>(
    host: &H,
    endpoint: &AcpHostEndpoint,
    harness_id: Option<&str>,
) {
    let Ok(cfg) = load_config(host).await else {
        return;
    };
    if !is_check_stale(host, &cfg, &endpoint.host_id, harness_id).await {
        return;
    }
    let req = ScheduleTimerReq {
        timer_id: Some(format!("nacho.acp-remote.piggyback-{}", endpoint.host_id)),
        delay_ms: PIGGYBACK_DELAY_MS,
        topic: AUTO_VERSION_CHECK_TOPIC.to_owned(),
        payload: json!({
            "opportunistic": true,
            "endpoint": endpoint,
            "harness_id": harness_id,
        }),
        owner_plugin_id: ID.to_owned(),
    };
    let _ = call_void(host, services::TIMER, "schedule", &req).await;
}

async fn is_check_stale<H: Host>(
    host: &H,
    cfg: &AcpRemoteConfig,
    host_id: &str,
    harness_id: Option<&str>,
) -> bool {
    let now = now_epoch_ms();
    let map = load_status_map(host).await;
    if let Some(id) = harness_id {
        return entry_is_stale(map.get(&cache_key(host_id, id)), now);
    }
    let Ok(harnesses) = effective_harnesses(host, cfg).await else {
        return false;
    };
    harnesses
        .iter()
        .filter(|h| h.enabled && h.update.is_some())
        .any(|h| entry_is_stale(map.get(&cache_key(host_id, &h.id)), now))
}

fn entry_is_stale(entry: Option<&AcpHarnessVersionStatus>, now_ms: u64) -> bool {
    let Some(st) = entry else {
        return true;
    };
    let Some(checked) = st.checked_at_ms else {
        return true;
    };
    now_ms.saturating_sub(checked) >= HOST_CHECK_STALE_MS
}

pub(crate) async fn handle_event<H: Host>(
    host: &H,
    topic: &str,
    payload: Value,
) -> Result<(), HostError> {
    match topic {
        AUTO_VERSION_CHECK_TOPIC => {
            if payload.get("opportunistic").and_then(Value::as_bool) == Some(true) {
                let endpoint = payload
                    .get("endpoint")
                    .cloned()
                    .and_then(|v| serde_json::from_value::<AcpHostEndpoint>(v).ok());
                let harness_id = payload
                    .get("harness_id")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let _ = run_opportunistic_check(host, endpoint, harness_id.as_deref()).await;
            } else {
                let _ = run_passive_startup_check(host).await;
            }
        }
        CLEAR_UPDATE_NOTICE_TOPIC => {
            let _ = clear_succeeded_notices(host).await;
        }
        _ => {}
    }
    Ok(())
}

async fn run_passive_startup_check<H: Host>(host: &H) -> Result<(), HostError> {
    let cfg = load_config(host).await?;
    let harnesses = effective_harnesses(host, &cfg).await?;
    let checkable: Vec<AcpHarnessProfile> = harnesses
        .into_iter()
        .filter(|h| h.enabled && h.update.is_some())
        .collect();
    if checkable.is_empty() {
        return Ok(());
    }
    let latest = fetch_all_latest(host, &checkable, false).await;
    if let Some(endpoint) = resolve_warm_endpoint_no_wake(host, &cfg).await
        && let Ok(probed) = probe_proxy_versions(host, &endpoint, &checkable).await
    {
        merge_probed_statuses(host, &endpoint.host_id, &probed.versions, &latest).await?;
        let _ = emit_updated(host).await;
        return Ok(());
    }
    refresh_cached_latest_only(host, &cfg.active_host_id, &checkable, &latest).await?;
    let _ = emit_updated(host).await;
    Ok(())
}

async fn run_opportunistic_check<H: Host>(
    host: &H,
    endpoint: Option<AcpHostEndpoint>,
    harness_id: Option<&str>,
) -> Result<(), HostError> {
    let cfg = load_config(host).await?;
    let endpoint = match endpoint {
        Some(ep) => ep,
        None => match resolve_warm_endpoint_no_wake(host, &cfg).await {
            Some(ep) => ep,
            None => return Ok(()),
        },
    };
    let targets = select_check_targets(host, &cfg, harness_id).await?;
    if targets.is_empty() {
        return Ok(());
    }
    let latest = fetch_all_latest(host, &targets, false).await;
    if let Ok(probed) = probe_proxy_versions(host, &endpoint, &targets).await {
        merge_probed_statuses(host, &endpoint.host_id, &probed.versions, &latest).await?;
        let _ = emit_updated(host).await;
    }
    Ok(())
}

pub(crate) async fn check_versions_rpc<H: Host>(
    host: &H,
    input: Value,
) -> Result<Value, HostError> {
    let req: AcpCheckVersionsReq = if input.is_null() {
        AcpCheckVersionsReq::default()
    } else {
        decode(input)?
    };
    let statuses = check_versions(host, &req).await?;
    encode(&statuses)
}

pub(crate) async fn check_versions<H: Host>(
    host: &H,
    req: &AcpCheckVersionsReq,
) -> Result<Vec<AcpHarnessVersionStatus>, HostError> {
    let cfg = load_config(host).await?;
    let targets = select_check_targets(host, &cfg, req.harness_id.as_deref()).await?;
    let latest = fetch_all_latest(host, &targets, req.force).await;
    if targets.is_empty() {
        return Ok(load_version_statuses(host, &cfg.active_host_id).await);
    }
    let body = AcpProxyVersionsCheckReq {
        harnesses: targets.clone(),
    };
    let (endpoint, probed): (AcpHostEndpoint, AcpProxyVersionsCheckRes) =
        post_proxy_json_with_retry(
            host,
            &cfg,
            ProxyCall::new("version-check", "/v1/versions/check", &body),
        )
        .await?;
    merge_probed_statuses(host, &endpoint.host_id, &probed.versions, &latest).await?;
    let _ = emit_updated(host).await;
    Ok(load_version_statuses(host, &endpoint.host_id).await)
}

pub(crate) async fn update_harness_rpc<H: Host>(
    host: &H,
    harness_id: &str,
) -> Result<AcpHarnessVersionStatus, HostError> {
    let cfg = load_config(host).await?;
    let harness = find_harness(host, &cfg, harness_id).await?;
    mark_phase_updating(host, &cfg.active_host_id, &harness).await?;
    let body = AcpProxyUpdateReq {
        harness: harness.clone(),
    };
    let call = ProxyCall::new("harness-update", "/v1/update", &body)
        .with_timeout(PROXY_INSTALL_TIMEOUT_MS);
    match post_proxy_json_with_retry::<_, _, AcpProxyUpdateRes>(host, &cfg, call).await {
        Ok((endpoint, res)) => finalize_update_success(host, &cfg, &endpoint, &harness, res).await,
        Err(err) => finalize_update_failure(host, &cfg.active_host_id, &harness, err.message).await,
    }
}

pub(crate) async fn update_all_harnesses_rpc<H: Host>(
    host: &H,
) -> Result<Vec<AcpHarnessVersionStatus>, HostError> {
    let cfg = load_config(host).await?;
    let harnesses = effective_harnesses(host, &cfg).await?;
    let statuses = load_version_statuses(host, &cfg.active_host_id).await;
    let outdated_ids: Vec<String> = harnesses
        .iter()
        .filter(|h| {
            h.update
                .as_ref()
                .and_then(|u| u.update_command.as_deref())
                .is_some_and(|c| !c.trim().is_empty())
        })
        .filter(|h| {
            statuses.iter().any(|st| {
                st.harness_id == h.id
                    && st.installed
                    && st.update_available
                    && st.phase != AcpUpdatePhase::Updating
            })
        })
        .map(|h| h.id.clone())
        .collect();
    if outdated_ids.is_empty() {
        return Ok(statuses);
    }
    mark_batch_updating(host, &cfg.active_host_id, &harnesses, &outdated_ids).await?;
    let mut results = Vec::with_capacity(outdated_ids.len());
    for id in outdated_ids {
        if let Ok(st) = update_harness_rpc(host, &id).await {
            results.push(st);
        }
    }
    Ok(results)
}

pub(crate) async fn dismiss_update_rpc<H: Host>(
    host: &H,
    input: Value,
) -> Result<Value, HostError> {
    let req: AcpDismissUpdateReq = if input.is_null() {
        AcpDismissUpdateReq::default()
    } else {
        decode(input)?
    };
    dismiss_update(host, &req).await?;
    Ok(json!({ "ok": true }))
}

pub(crate) async fn dismiss_update<H: Host>(
    host: &H,
    req: &AcpDismissUpdateReq,
) -> Result<(), HostError> {
    let cfg = load_config(host).await?;
    let mut statuses = load_status_map(host).await;
    let mut dismissed = load_dismissed_map(host).await;
    let prefix = format!("{}:", cfg.active_host_id);
    if let Some(id) = req.harness_id.as_deref() {
        let key = cache_key(&cfg.active_host_id, id);
        dismiss_single(&mut statuses, &mut dismissed, &key, req.latest_version.as_deref());
    } else {
        let keys: Vec<String> = statuses
            .keys()
            .filter(|k| k.starts_with(&prefix))
            .cloned()
            .collect();
        for key in keys {
            dismiss_single(&mut statuses, &mut dismissed, &key, None);
        }
    }
    store::put(host, NAMESPACE, VERSION_STATUSES_KEY, &statuses).await?;
    store::put(host, NAMESPACE, DISMISSED_UPDATES_KEY, &dismissed).await?;
    emit_updated(host).await
}

fn dismiss_single(
    statuses: &mut StatusMap,
    dismissed: &mut DismissedMap,
    key: &str,
    explicit_version: Option<&str>,
) {
    if let Some(st) = statuses.get_mut(key) {
        if let Some(ver) = explicit_version.or(st.latest_version.as_deref()) {
            dismissed.insert(key.to_owned(), ver.to_owned());
        }
        if matches!(
            st.phase,
            AcpUpdatePhase::Failed | AcpUpdatePhase::Unchanged | AcpUpdatePhase::Succeeded
        ) {
            st.phase = AcpUpdatePhase::Idle;
            st.message = None;
        }
    } else if let Some(ver) = explicit_version {
        dismissed.insert(key.to_owned(), ver.to_owned());
    }
}

async fn mark_phase_updating<H: Host>(
    host: &H,
    host_id: &str,
    harness: &AcpHarnessProfile,
) -> Result<(), HostError> {
    let mut map = load_status_map(host).await;
    let key = cache_key(host_id, &harness.id);
    let entry = map.entry(key).or_insert_with(|| AcpHarnessVersionStatus {
        harness_id: harness.id.clone(),
        host_id: host_id.to_owned(),
        installed: true,
        ..AcpHarnessVersionStatus::default()
    });
    entry.phase = AcpUpdatePhase::Updating;
    entry.message = Some(format!("Updating {}...", harness.label));
    store::put(host, NAMESPACE, VERSION_STATUSES_KEY, &map).await?;
    emit_updated(host).await
}

async fn mark_batch_updating<H: Host>(
    host: &H,
    host_id: &str,
    harnesses: &[AcpHarnessProfile],
    ids: &[String],
) -> Result<(), HostError> {
    let mut map = load_status_map(host).await;
    for id in ids {
        let label = harnesses
            .iter()
            .find(|h| &h.id == id)
            .map_or(id.as_str(), |h| h.label.as_str());
        let key = cache_key(host_id, id);
        let entry = map.entry(key).or_insert_with(|| AcpHarnessVersionStatus {
            harness_id: id.clone(),
            host_id: host_id.to_owned(),
            installed: true,
            ..AcpHarnessVersionStatus::default()
        });
        entry.phase = AcpUpdatePhase::Updating;
        entry.message = Some(format!("Updating {label}..."));
    }
    store::put(host, NAMESPACE, VERSION_STATUSES_KEY, &map).await?;
    emit_updated(host).await
}

async fn finalize_update_success<H: Host>(
    host: &H,
    cfg: &AcpRemoteConfig,
    endpoint: &AcpHostEndpoint,
    harness: &AcpHarnessProfile,
    res: AcpProxyUpdateRes,
) -> Result<AcpHarnessVersionStatus, HostError> {
    let now = now_epoch_ms();
    let latest = fetch_latest_version(host, harness, true).await;
    let installed_version = res.installed_version.clone();
    let still_behind = match (installed_version.as_deref(), latest.as_deref()) {
        (Some(inst), Some(lat)) => is_newer(inst, lat),
        _ => false,
    };
    let (phase, message) = if still_behind {
        let msg = match (installed_version.as_deref(), latest.as_deref()) {
            (Some(inst), Some(lat)) => format!("Still on v{inst} (latest v{lat})"),
            _ => "Version did not change".to_owned(),
        };
        (AcpUpdatePhase::Unchanged, msg)
    } else {
        let msg = match installed_version.as_deref() {
            Some(ver) => format!("Updated to v{ver}"),
            None => "Updated".to_owned(),
        };
        (AcpUpdatePhase::Succeeded, msg)
    };
    let status = AcpHarnessVersionStatus {
        harness_id: harness.id.clone(),
        host_id: endpoint.host_id.clone(),
        installed: res.installed,
        installed_version,
        latest_version: latest,
        update_available: res.installed && still_behind,
        phase,
        message: Some(message),
        checked_at_ms: Some(now),
        updated_at_ms: Some(now),
    };
    save_single_status(host, &status).await?;
    if phase == AcpUpdatePhase::Succeeded {
        clear_dismissed(host, &endpoint.host_id, &harness.id).await;
        let _ = refresh_models_on_sign_in(host, endpoint, harness, true).await;
        notify_host_persist(host, &cfg.active_host_id).await;
        sync_provider_preset(host, cfg).await;
        schedule_clear_notice(host).await;
    }
    let _ = emit_updated(host).await;
    Ok(status)
}

async fn finalize_update_failure<H: Host>(
    host: &H,
    host_id: &str,
    harness: &AcpHarnessProfile,
    error_message: String,
) -> Result<AcpHarnessVersionStatus, HostError> {
    let now = now_epoch_ms();
    let mut map = load_status_map(host).await;
    let key = cache_key(host_id, &harness.id);
    let mut status = map.remove(&key).unwrap_or_else(|| AcpHarnessVersionStatus {
        harness_id: harness.id.clone(),
        host_id: host_id.to_owned(),
        installed: true,
        ..AcpHarnessVersionStatus::default()
    });
    status.phase = AcpUpdatePhase::Failed;
    status.message = Some(concise_error(&error_message));
    status.updated_at_ms = Some(now);
    map.insert(key, status.clone());
    store::put(host, NAMESPACE, VERSION_STATUSES_KEY, &map).await?;
    let _ = emit_updated(host).await;
    Ok(status)
}

async fn clear_succeeded_notices<H: Host>(host: &H) -> Result<(), HostError> {
    let mut map = load_status_map(host).await;
    let mut changed = false;
    for st in map.values_mut() {
        if st.phase == AcpUpdatePhase::Succeeded {
            st.phase = AcpUpdatePhase::Idle;
            st.message = None;
            changed = true;
        }
    }
    if changed {
        store::put(host, NAMESPACE, VERSION_STATUSES_KEY, &map).await?;
        let _ = emit_updated(host).await;
    }
    Ok(())
}

async fn select_check_targets<H: Host>(
    host: &H,
    cfg: &AcpRemoteConfig,
    harness_id: Option<&str>,
) -> Result<Vec<AcpHarnessProfile>, HostError> {
    let harnesses = effective_harnesses(host, cfg).await?;
    Ok(harnesses
        .into_iter()
        .filter(|h| harness_id.is_none_or(|id| h.id == id))
        .filter(|h| h.update.is_some())
        .collect())
}

async fn resolve_warm_endpoint_no_wake<H: Host>(
    host: &H,
    cfg: &AcpRemoteConfig,
) -> Option<AcpHostEndpoint> {
    if cfg.disabled_hosts.contains(&cfg.active_host_id) {
        return None;
    }
    if cfg.active_host_id == STATIC_HOST_ID {
        let url = cfg.static_http.endpoint_url.trim();
        if url.is_empty() {
            return None;
        }
        let mut headers = cfg.static_http.extra_headers.clone();
        if !cfg.static_http.bearer_token.trim().is_empty() {
            headers.insert(
                "authorization".to_owned(),
                format!("Bearer {}", cfg.static_http.bearer_token.trim()),
            );
        }
        return Some(AcpHostEndpoint {
            host_id: STATIC_HOST_ID.to_owned(),
            endpoint_url: url.to_owned(),
            headers,
            ephemeral: false,
        });
    }
    let hosts = filtered_hosts(host).await.ok()?;
    let desc = hosts.get(&cfg.active_host_id)?;
    let val = host.call(&desc.service, "peek_endpoint", Value::Null).await.ok()?;
    if val.is_null() {
        return None;
    }
    serde_json::from_value(val).ok()
}

async fn probe_proxy_versions<H: Host>(
    host: &H,
    endpoint: &AcpHostEndpoint,
    harnesses: &[AcpHarnessProfile],
) -> Result<AcpProxyVersionsCheckRes, HostError> {
    let mut headers = endpoint.headers.clone();
    headers.insert("content-type".to_owned(), "application/json".to_owned());
    let body = serde_json::to_string(&AcpProxyVersionsCheckReq {
        harnesses: harnesses.to_vec(),
    })
    .map_err(|err| HostError::new("serialize", err.to_string()))?;
    let http_req = HttpRequest {
        method: "POST".to_owned(),
        url: append_url_path(&endpoint.endpoint_url, "/v1/versions/check"),
        headers,
        body: Some(body),
        timeout_ms: Some(PROXY_JSON_TIMEOUT_MS),
    };
    let resp: HttpResponse = call_json(host, services::HTTP, "request", &http_req).await?;
    if resp.status >= 400 {
        return Err(HostError::new(
            "acp_versions_http",
            format!("Version probe returned HTTP {}", resp.status),
        ));
    }
    serde_json::from_str(&resp.body)
        .map_err(|err| HostError::new("acp_versions_decode", err.to_string()))
}

async fn fetch_all_latest<H: Host>(
    host: &H,
    harnesses: &[AcpHarnessProfile],
    force: bool,
) -> BTreeMap<String, Option<String>> {
    let mut out = BTreeMap::new();
    for harness in harnesses {
        let ver = fetch_latest_version(host, harness, force).await;
        out.insert(harness.id.clone(), ver);
    }
    out
}

async fn fetch_latest_version<H: Host>(
    host: &H,
    harness: &AcpHarnessProfile,
    force: bool,
) -> Option<String> {
    let source = harness.update.as_ref()?.latest_source.as_ref()?;
    let now = now_epoch_ms();
    let mut cache = load_latest_map(host).await;
    if !force
        && let Some(entry) = cache.get(&harness.id)
        && is_latest_fresh(entry, now)
    {
        return entry.version.clone().or_else(|| entry.last_known.clone());
    }
    let prev_known = cache.get(&harness.id).and_then(|e| e.last_known.clone());
    let fetched = query_latest_source(host, source).await;
    let next = CachedLatestVersion {
        version: fetched.clone(),
        fetched_at_ms: now,
        last_known: fetched.clone().or(prev_known),
    };
    let resolved = next.version.clone().or_else(|| next.last_known.clone());
    cache.insert(harness.id.clone(), next);
    let _ = store::put(host, NAMESPACE, LATEST_VERSIONS_KEY, &cache).await;
    resolved
}

fn is_latest_fresh(entry: &CachedLatestVersion, now_ms: u64) -> bool {
    let ttl = if entry.version.is_some() {
        LATEST_HIT_TTL_MS
    } else {
        LATEST_MISS_TTL_MS
    };
    entry.fetched_at_ms > 0 && now_ms.saturating_sub(entry.fetched_at_ms) < ttl
}

async fn query_latest_source<H: Host>(
    host: &H,
    source: &AcpLatestVersionSource,
) -> Option<String> {
    let (url, pointer) = match source {
        AcpLatestVersionSource::JsonHttp { url, pointer } => (url.as_str(), Some(pointer.as_str())),
        AcpLatestVersionSource::PlainTextHttp { url } => (url.as_str(), None),
    };
    let mut headers = BTreeMap::new();
    headers.insert(
        "accept".to_owned(),
        "application/json, text/plain;q=0.9".to_owned(),
    );
    headers.insert("user-agent".to_owned(), "nacho-acp-remote/0.1".to_owned());
    let req = HttpRequest {
        method: "GET".to_owned(),
        url: url.to_owned(),
        headers,
        body: None,
        timeout_ms: Some(UPSTREAM_TIMEOUT_MS),
    };
    let resp: HttpResponse = call_json(host, services::HTTP, "request", &req).await.ok()?;
    if resp.status >= 400 {
        return None;
    }
    match pointer {
        Some(ptr) => {
            let val: Value = serde_json::from_str(&resp.body).ok()?;
            val.pointer(ptr).and_then(Value::as_str).and_then(extract_semver)
        }
        None => extract_semver(&resp.body),
    }
}

async fn merge_probed_statuses<H: Host>(
    host: &H,
    host_id: &str,
    probed: &[AcpProxyInstalledVersion],
    latest: &BTreeMap<String, Option<String>>,
) -> Result<(), HostError> {
    let now = now_epoch_ms();
    let mut map = load_status_map(host).await;
    for item in probed {
        let key = cache_key(host_id, &item.harness_id);
        let prev = map.get(&key);
        let lat = latest
            .get(&item.harness_id)
            .cloned()
            .flatten()
            .or_else(|| prev.and_then(|p| p.latest_version.clone()));
        let update_available = item.installed
            && match (item.version.as_deref(), lat.as_deref()) {
                (Some(inst), Some(l)) => is_newer(inst, l),
                _ => false,
            };
        let keep_phase = prev.is_some_and(|p| p.phase == AcpUpdatePhase::Updating);
        let (phase, message) = if keep_phase {
            (
                AcpUpdatePhase::Updating,
                prev.and_then(|p| p.message.clone()),
            )
        } else {
            (AcpUpdatePhase::Idle, None)
        };
        map.insert(
            key,
            AcpHarnessVersionStatus {
                harness_id: item.harness_id.clone(),
                host_id: host_id.to_owned(),
                installed: item.installed,
                installed_version: item.version.clone(),
                latest_version: lat,
                update_available,
                phase,
                message,
                checked_at_ms: Some(now),
                updated_at_ms: prev.and_then(|p| p.updated_at_ms),
            },
        );
    }
    store::put(host, NAMESPACE, VERSION_STATUSES_KEY, &map).await
}

async fn refresh_cached_latest_only<H: Host>(
    host: &H,
    host_id: &str,
    harnesses: &[AcpHarnessProfile],
    latest: &BTreeMap<String, Option<String>>,
) -> Result<(), HostError> {
    let mut map = load_status_map(host).await;
    let mut changed = false;
    for h in harnesses {
        let key = cache_key(host_id, &h.id);
        if let Some(st) = map.get_mut(&key)
            && let Some(Some(lat)) = latest.get(&h.id)
        {
            st.latest_version = Some(lat.clone());
            st.update_available = st.installed
                && st
                    .installed_version
                    .as_deref()
                    .is_some_and(|inst| is_newer(inst, lat));
            changed = true;
        }
    }
    if changed {
        store::put(host, NAMESPACE, VERSION_STATUSES_KEY, &map).await?;
    }
    Ok(())
}

async fn save_single_status<H: Host>(
    host: &H,
    status: &AcpHarnessVersionStatus,
) -> Result<(), HostError> {
    let mut map = load_status_map(host).await;
    map.insert(cache_key(&status.host_id, &status.harness_id), status.clone());
    store::put(host, NAMESPACE, VERSION_STATUSES_KEY, &map).await
}

async fn clear_dismissed<H: Host>(host: &H, host_id: &str, harness_id: &str) {
    let mut map = load_dismissed_map(host).await;
    if map.remove(&cache_key(host_id, harness_id)).is_some() {
        let _ = store::put(host, NAMESPACE, DISMISSED_UPDATES_KEY, &map).await;
    }
}

async fn load_status_map<H: Host>(host: &H) -> StatusMap {
    store::get(host, NAMESPACE, VERSION_STATUSES_KEY)
        .await
        .ok()
        .flatten()
        .unwrap_or_default()
}

async fn load_latest_map<H: Host>(host: &H) -> LatestMap {
    store::get(host, NAMESPACE, LATEST_VERSIONS_KEY)
        .await
        .ok()
        .flatten()
        .unwrap_or_default()
}

async fn load_dismissed_map<H: Host>(host: &H) -> DismissedMap {
    store::get(host, NAMESPACE, DISMISSED_UPDATES_KEY)
        .await
        .ok()
        .flatten()
        .unwrap_or_default()
}

fn concise_error(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "Update failed".to_owned();
    }
    trimmed.chars().take(120).collect()
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) fn now_epoch_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) fn now_epoch_ms() -> u64 {
    js_sys::Date::now() as u64
}

use std::collections::BTreeMap;

use nacho_contracts::acp_remote::{
    AcpHarnessProfile, AcpHostEndpoint, AcpProxyUsageLimitsBatchReq, AcpProxyUsageLimitsBatchRes,
    AcpProxyUsageLimitsReq, AcpProxyUsageLimitsRes, AcpRemoteConfig, AcpUsageLimitsProbe,
};
use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::services;
use nacho_contracts::topics;
use nacho_contracts::usage::{
    ReadUsageLimitsReq, UsageLimitSnapshot, UsageLimitWindow, UsageLimitsRes,
};
use serde_json::{Value, json};

use crate::api::{
    append_url_path, effective_harnesses, load_config, resolve_active_endpoint,
    resolve_active_endpoint_opt,
};
use crate::auth::is_retryable_http_status;
use crate::host::{Host, HostError, call_json, decode, encode, join_all};
use crate::manifest::{NAMESPACE, STATIC_HOST_ID};
use crate::store;

const PASSIVE_LIMITS_KEY: &str = "passive_usage_limits";
const PROBE_TIMEOUT_MS: u64 = 20_000;

type PassiveLimitsMap = BTreeMap<String, Vec<UsageLimitWindow>>;

enum BatchLimitsAttempt {
    Ok(AcpProxyUsageLimitsBatchRes),
    NotFound,
    Retryable(HostError),
    Fatal(HostError),
}

fn cache_key(host_id: &str, harness_id: &str) -> String {
    format!("{host_id}:{harness_id}")
}

pub(crate) async fn record_passive_limits<H: Host>(
    host: &H,
    host_id: &str,
    harness_id: &str,
    windows: Vec<UsageLimitWindow>,
) {
    if windows.is_empty() {
        return;
    }
    let mut map: PassiveLimitsMap = store::get(host, NAMESPACE, PASSIVE_LIMITS_KEY)
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
    let key = cache_key(host_id, harness_id);
    let existing = map.entry(key).or_default();
    merge_windows(existing, windows);
    if store::put(host, NAMESPACE, PASSIVE_LIMITS_KEY, &map)
        .await
        .is_ok()
    {
        let _ = host
            .emit(
                topics::USAGE_UPDATED,
                json!({ "source_id": format!("acp_{harness_id}"), "host_id": host_id }),
            )
            .await;
    }
}

pub(crate) async fn read_usage_limits_rpc<H: Host>(
    host: &H,
    input: Value,
) -> Result<Value, HostError> {
    let req: ReadUsageLimitsReq = if input.is_null() {
        ReadUsageLimitsReq::default()
    } else {
        decode(input)?
    };
    let cfg = load_config(host).await?;
    let harnesses = effective_harnesses(host, &cfg).await?;
    let targets: Vec<AcpHarnessProfile> = harnesses
        .into_iter()
        .filter(|h| h.enabled && !matches!(h.launch.usage_limits_probe, AcpUsageLimitsProbe::None))
        .filter(|h| req.harness_id.as_deref().is_none_or(|id| id == h.id))
        .collect();
    if targets.is_empty() {
        return encode(&UsageLimitsRes::default());
    }
    let endpoint = match resolve_active_endpoint(host, &cfg, None).await {
        Ok(ep) => ep,
        Err(_) => return encode(&UsageLimitsRes::default()),
    };
    let passive: PassiveLimitsMap = store::get(host, NAMESPACE, PASSIVE_LIMITS_KEY)
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
    let snapshots = fetch_usage_snapshots(host, &cfg, endpoint, &targets, (req.force, &passive))
        .await;
    encode(&UsageLimitsRes { snapshots })
}

async fn fetch_usage_snapshots<H: Host>(
    host: &H,
    cfg: &AcpRemoteConfig,
    endpoint: AcpHostEndpoint,
    targets: &[AcpHarnessProfile],
    opts: (bool, &PassiveLimitsMap),
) -> Vec<UsageLimitSnapshot> {
    let (force, passive) = opts;
    let (endpoint, attempt) = fetch_batch_with_retry(host, cfg, endpoint, targets, force).await;
    let checked_at_ms = crate::updates::now_epoch_ms();
    match attempt {
        BatchLimitsAttempt::Ok(batch) => {
            build_batch_snapshots(&endpoint, targets, batch, passive, checked_at_ms)
        }
        BatchLimitsAttempt::NotFound => {
            fetch_fallback_concurrent(host, &endpoint, targets, force, passive).await
        }
        BatchLimitsAttempt::Retryable(err) | BatchLimitsAttempt::Fatal(err) => targets
            .iter()
            .map(|harness| {
                error_snapshot(
                    &endpoint,
                    harness,
                    passive_for(passive, &endpoint.host_id, &harness.id),
                    checked_at_ms,
                    err.message.clone(),
                )
            })
            .collect(),
    }
}

async fn fetch_batch_with_retry<H: Host>(
    host: &H,
    cfg: &AcpRemoteConfig,
    endpoint: AcpHostEndpoint,
    targets: &[AcpHarnessProfile],
    force: bool,
) -> (AcpHostEndpoint, BatchLimitsAttempt) {
    let first = post_limits_batch(host, &endpoint, targets, force).await;
    if matches!(first, BatchLimitsAttempt::Retryable(_)) && cfg.active_host_id != STATIC_HOST_ID
        && let Ok(refreshed) = resolve_active_endpoint_opt(host, cfg, None, true).await
    {
        let second = post_limits_batch(host, &refreshed, targets, force).await;
        return (refreshed, second);
    }
    (endpoint, first)
}

async fn post_limits_batch<H: Host>(
    host: &H,
    endpoint: &AcpHostEndpoint,
    targets: &[AcpHarnessProfile],
    force: bool,
) -> BatchLimitsAttempt {
    let mut headers = endpoint.headers.clone();
    headers.insert("content-type".to_owned(), "application/json".to_owned());
    let payload = AcpProxyUsageLimitsBatchReq {
        harnesses: targets
            .iter()
            .cloned()
            .map(|harness| AcpProxyUsageLimitsReq { harness, force })
            .collect(),
        force,
    };
    let body = match serde_json::to_string(&payload) {
        Ok(text) => text,
        Err(err) => return BatchLimitsAttempt::Fatal(HostError::new("encode_error", err.to_string())),
    };
    let http_req = HttpRequest {
        method: "POST".to_owned(),
        url: append_url_path(&endpoint.endpoint_url, "/v1/usage/limits/batch"),
        headers,
        body: Some(body),
        timeout_ms: Some(PROBE_TIMEOUT_MS),
    };
    let resp: HttpResponse = match call_json(host, services::HTTP, "request", &http_req).await {
        Ok(resp) => resp,
        Err(err) => return BatchLimitsAttempt::Retryable(err),
    };
    if resp.status == 404 {
        return BatchLimitsAttempt::NotFound;
    }
    if resp.status >= 400 {
        let err = HostError::new("acp_usage_http", extract_http_error(resp.status, &resp.body));
        return if is_retryable_http_status(resp.status) {
            BatchLimitsAttempt::Retryable(err)
        } else {
            BatchLimitsAttempt::Fatal(err)
        };
    }
    match serde_json::from_str::<AcpProxyUsageLimitsBatchRes>(&resp.body) {
        Ok(parsed) => BatchLimitsAttempt::Ok(parsed),
        Err(err) => BatchLimitsAttempt::Fatal(HostError::new(
            "acp_usage_decode",
            format!("Invalid usage limits batch response: {err}"),
        )),
    }
}

fn build_batch_snapshots(
    endpoint: &AcpHostEndpoint,
    targets: &[AcpHarnessProfile],
    batch: AcpProxyUsageLimitsBatchRes,
    passive: &PassiveLimitsMap,
    checked_at_ms: u64,
) -> Vec<UsageLimitSnapshot> {
    let mut by_id: BTreeMap<String, _> = batch
        .items
        .into_iter()
        .map(|item| (item.harness_id.clone(), item))
        .collect();
    targets
        .iter()
        .map(|harness| {
            let passive_windows = passive_for(passive, &endpoint.host_id, &harness.id);
            match by_id.remove(&harness.id) {
                Some(item) if item.error.is_none() => match item.result {
                    Some(res) => ok_snapshot(endpoint, harness, res, passive_windows, checked_at_ms),
                    None => error_snapshot(
                        endpoint,
                        harness,
                        passive_windows,
                        checked_at_ms,
                        "Missing usage limits result".to_owned(),
                    ),
                },
                Some(item) => error_snapshot(
                    endpoint,
                    harness,
                    passive_windows,
                    checked_at_ms,
                    item.error
                        .unwrap_or_else(|| "Usage limits probe failed".to_owned()),
                ),
                None => error_snapshot(
                    endpoint,
                    harness,
                    passive_windows,
                    checked_at_ms,
                    "Missing usage limits batch item".to_owned(),
                ),
            }
        })
        .collect()
}

async fn fetch_fallback_concurrent<H: Host>(
    host: &H,
    endpoint: &AcpHostEndpoint,
    targets: &[AcpHarnessProfile],
    force: bool,
    passive: &PassiveLimitsMap,
) -> Vec<UsageLimitSnapshot> {
    let futures: Vec<_> = targets
        .iter()
        .map(|harness| {
            let passive_windows = passive_for(passive, &endpoint.host_id, &harness.id);
            probe_harness_limits(host, endpoint, harness, force, passive_windows)
        })
        .collect();
    join_all(futures).await
}

async fn probe_harness_limits<H: Host>(
    host: &H,
    endpoint: &AcpHostEndpoint,
    harness: &AcpHarnessProfile,
    force: bool,
    passive_windows: Vec<UsageLimitWindow>,
) -> UsageLimitSnapshot {
    let checked_at_ms = crate::updates::now_epoch_ms();
    match fetch_proxy_limits(host, endpoint, harness, force).await {
        Ok(res) => ok_snapshot(endpoint, harness, res, passive_windows, checked_at_ms),
        Err(err) => error_snapshot(endpoint, harness, passive_windows, checked_at_ms, err.message),
    }
}

async fn fetch_proxy_limits<H: Host>(
    host: &H,
    endpoint: &AcpHostEndpoint,
    harness: &AcpHarnessProfile,
    force: bool,
) -> Result<AcpProxyUsageLimitsRes, HostError> {
    let mut headers = endpoint.headers.clone();
    headers.insert("content-type".to_owned(), "application/json".to_owned());
    let body = serde_json::to_string(&AcpProxyUsageLimitsReq {
        harness: harness.clone(),
        force,
    })
    .map_err(|e| HostError::new("encode_error", e.to_string()))?;
    let http_req = HttpRequest {
        method: "POST".to_owned(),
        url: append_url_path(&endpoint.endpoint_url, "/v1/usage/limits"),
        headers,
        body: Some(body),
        timeout_ms: Some(PROBE_TIMEOUT_MS),
    };
    let resp: HttpResponse = call_json(host, services::HTTP, "request", &http_req).await?;
    if resp.status >= 400 {
        return Err(HostError::new(
            "acp_usage_http",
            extract_http_error(resp.status, &resp.body),
        ));
    }
    serde_json::from_str(&resp.body).map_err(|e| {
        HostError::new(
            "acp_usage_decode",
            format!("Invalid usage limits response: {e}"),
        )
    })
}

fn ok_snapshot(
    endpoint: &AcpHostEndpoint,
    harness: &AcpHarnessProfile,
    mut res: AcpProxyUsageLimitsRes,
    passive_windows: Vec<UsageLimitWindow>,
    checked_at_ms: u64,
) -> UsageLimitSnapshot {
    merge_missing_windows(&mut res.windows, passive_windows);
    UsageLimitSnapshot {
        source_id: format!("acp_{}", harness.id),
        source_label: harness.label.clone(),
        icon: harness.icon.clone(),
        host_id: endpoint.host_id.clone(),
        plan: res.plan,
        banked_resets: res.banked_resets,
        checked_at_ms,
        windows: res.windows,
        detail: res.detail,
    }
}

fn error_snapshot(
    endpoint: &AcpHostEndpoint,
    harness: &AcpHarnessProfile,
    passive_windows: Vec<UsageLimitWindow>,
    checked_at_ms: u64,
    detail: String,
) -> UsageLimitSnapshot {
    UsageLimitSnapshot {
        source_id: format!("acp_{}", harness.id),
        source_label: harness.label.clone(),
        icon: harness.icon.clone(),
        host_id: endpoint.host_id.clone(),
        plan: None,
        banked_resets: None,
        checked_at_ms,
        windows: passive_windows,
        detail: Some(detail),
    }
}

fn passive_for(passive: &PassiveLimitsMap, host_id: &str, harness_id: &str) -> Vec<UsageLimitWindow> {
    passive
        .get(&cache_key(host_id, harness_id))
        .cloned()
        .unwrap_or_default()
}

fn extract_http_error(status: u16, body: &str) -> String {
    serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| v.get("error").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_else(|| format!("HTTP {status}"))
}

fn merge_windows(target: &mut Vec<UsageLimitWindow>, incoming: Vec<UsageLimitWindow>) {
    for win in incoming {
        if let Some(existing) = target.iter_mut().find(|w| w.id == win.id) {
            *existing = win;
        } else {
            target.push(win);
        }
    }
}

fn merge_missing_windows(target: &mut Vec<UsageLimitWindow>, passive: Vec<UsageLimitWindow>) {
    for win in passive {
        if !target.iter().any(|w| w.id == win.id) {
            target.push(win);
        }
    }
}

use std::collections::BTreeMap;

use nacho_contracts::acp_remote::{
    AcpHarnessProfile, AcpHostEndpoint, AcpProxyUsageLimitsReq, AcpProxyUsageLimitsRes,
    AcpRemoteConfig, AcpUsageLimitsProbe,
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
};
use crate::host::{Host, HostError, call_json, decode, encode};
use crate::manifest::NAMESPACE;
use crate::store;

const PASSIVE_LIMITS_KEY: &str = "passive_usage_limits";
const PROBE_TIMEOUT_MS: u64 = 20_000;

type PassiveLimitsMap = BTreeMap<String, Vec<UsageLimitWindow>>;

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
    let endpoint = match resolve_active_endpoint(host, &cfg, "usage-limits").await {
        Ok(ep) => ep,
        Err(_) => return encode(&UsageLimitsRes::default()),
    };
    let passive: PassiveLimitsMap = store::get(host, NAMESPACE, PASSIVE_LIMITS_KEY)
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
    let mut snapshots = Vec::with_capacity(targets.len());
    for harness in targets {
        let passive_windows = passive
            .get(&cache_key(&endpoint.host_id, &harness.id))
            .cloned()
            .unwrap_or_default();
        let snap = probe_harness_limits(host, &cfg, &endpoint, &harness, passive_windows).await;
        snapshots.push(snap);
    }
    encode(&UsageLimitsRes { snapshots })
}

async fn probe_harness_limits<H: Host>(
    host: &H,
    _cfg: &AcpRemoteConfig,
    endpoint: &AcpHostEndpoint,
    harness: &AcpHarnessProfile,
    passive_windows: Vec<UsageLimitWindow>,
) -> UsageLimitSnapshot {
    let checked_at_ms = now_ms();
    match fetch_proxy_limits(host, endpoint, harness).await {
        Ok(mut res) => {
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
        Err(err) => UsageLimitSnapshot {
            source_id: format!("acp_{}", harness.id),
            source_label: harness.label.clone(),
            icon: harness.icon.clone(),
            host_id: endpoint.host_id.clone(),
            plan: None,
            banked_resets: None,
            checked_at_ms,
            windows: passive_windows,
            detail: Some(err.message),
        },
    }
}

async fn fetch_proxy_limits<H: Host>(
    host: &H,
    endpoint: &AcpHostEndpoint,
    harness: &AcpHarnessProfile,
) -> Result<AcpProxyUsageLimitsRes, HostError> {
    let mut headers = endpoint.headers.clone();
    headers.insert("content-type".to_owned(), "application/json".to_owned());
    let body = serde_json::to_string(&AcpProxyUsageLimitsReq {
        harness: harness.clone(),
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
        let detail = serde_json::from_str::<Value>(&resp.body)
            .ok()
            .and_then(|v| v.get("error").and_then(Value::as_str).map(str::to_owned))
            .unwrap_or_else(|| format!("HTTP {}", resp.status));
        return Err(HostError::new("acp_usage_http", detail));
    }
    serde_json::from_str(&resp.body).map_err(|e| {
        HostError::new(
            "acp_usage_decode",
            format!("Invalid usage limits response: {e}"),
        )
    })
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

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) fn now_ms() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|dur| u64::try_from(dur.as_millis()).ok())
        .unwrap_or(0)
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) fn now_ms() -> u64 {
    js_sys::Date::now().max(0.0) as u64
}

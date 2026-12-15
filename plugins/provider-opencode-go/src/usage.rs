use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};

use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::providers::{ReadEnvKeyReq, ReadEnvKeyRes, ResolveModelReq, ResolveModelRes};
use nacho_contracts::services;
use nacho_contracts::usage::{
    ReadUsageLimitsReq, UsageLimitSnapshot, UsageLimitWindow, UsageLimitsRes, UsageWindowKind,
};
use serde::Deserialize;
use serde_json::Value;

use crate::api::inference_root;
use crate::host::{Host, HostError, decode, encode, now_ms};
use crate::manifest::{HOST_ID, SOURCE_ID, SOURCE_LABEL};
use crate::preset;
use crate::rfc3339;

const ENV_KEY_NAME: &str = "OPENCODE_API_KEY";
const USAGE_TIMEOUT_MS: u64 = 15_000;
const CACHE_TTL_MS: u64 = 60_000;
const ROLLING_WINDOW_MINS: u32 = 300;
const WEEKLY_WINDOW_MINS: u32 = 10_080;
const MONTHLY_WINDOW_MINS: u32 = 43_200;

#[cfg(target_os = "wasi")]
const SYNC: nacho_sdk::ephemeral::Ephemeral = nacho_sdk::ephemeral::Ephemeral("opencode_go_usage");

struct CachedSnapshot {
    #[cfg(target_os = "wasi")]
    generation: Option<u64>,
    url: String,
    key_fingerprint: u64,
    fetched_at_ms: u64,
    snapshot: UsageLimitSnapshot,
}

static CACHE: OnceLock<Mutex<Option<CachedSnapshot>>> = OnceLock::new();

#[derive(Debug, Deserialize)]
struct GoUsageEnvelope {
    #[serde(default)]
    usage: Option<GoUsageBuckets>,
}

#[derive(Debug, Deserialize)]
struct GoUsageBuckets {
    #[serde(default)]
    rolling: Option<GoUsageWindow>,
    #[serde(default)]
    weekly: Option<GoUsageWindow>,
    #[serde(default)]
    monthly: Option<GoUsageWindow>,
}

#[derive(Debug, Deserialize)]
struct GoUsageWindow {
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    percent: Option<f64>,
    #[serde(default, rename = "resetsAt")]
    resets_at: Option<String>,
}

struct ResolvedAuth {
    api_key: String,
    url: String,
}

pub(crate) async fn read_usage_limits<H: Host>(
    host: &H,
    input: Value,
) -> Result<Value, HostError> {
    let req: ReadUsageLimitsReq = if input.is_null() {
        ReadUsageLimitsReq::default()
    } else {
        decode(input)?
    };
    if let Some(target) = req
        .harness_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        && target != SOURCE_ID
    {
        return encode(&UsageLimitsRes::default());
    }
    let Some(auth) = resolve_auth(host).await else {
        clear_cache_entry();
        return encode(&UsageLimitsRes::default());
    };
    let fingerprint = key_fingerprint(&auth.api_key);
    let now = now_ms();
    if !req.force
        && let Some(snapshot) = read_fresh_cache(&auth.url, fingerprint, now)
    {
        return encode(&UsageLimitsRes {
            snapshots: vec![snapshot],
        });
    }
    let (snapshot, cacheable) = fetch_usage_snapshot(host, &auth, now).await;
    if cacheable {
        write_cache_entry(CachedSnapshot {
            #[cfg(target_os = "wasi")]
            generation: SYNC.increment("generation", 0).ok(),
            url: auth.url,
            key_fingerprint: fingerprint,
            fetched_at_ms: now,
            snapshot: snapshot.clone(),
        });
    } else {
        clear_cache_entry();
    }
    encode(&UsageLimitsRes {
        snapshots: vec![snapshot],
    })
}

async fn resolve_auth<H: Host>(host: &H) -> Option<ResolvedAuth> {
    let req = ResolveModelReq {
        provider_id: Some(SOURCE_ID.to_owned()),
        ..ResolveModelReq::default()
    };
    let resolved = encode(&req)
        .ok()
        .map(|payload| host.call(services::PROVIDERS, "resolve_model", payload));
    let resolved = match resolved {
        Some(fut) => fut
            .await
            .ok()
            .and_then(|val| decode::<ResolveModelRes>(val).ok()),
        None => None,
    };
    let configured_base = resolved.as_ref().and_then(|r| r.config.base_url.clone());
    let stored_key = resolved
        .and_then(|r| r.config.api_key)
        .and_then(non_empty_owned);
    let api_key = match stored_key {
        Some(key) => key,
        None => read_env_api_key(host).await?,
    };
    let root = inference_root(configured_base.as_deref());
    Some(ResolvedAuth {
        api_key,
        url: format!("{root}/v1/usage"),
    })
}

async fn read_env_api_key<H: Host>(host: &H) -> Option<String> {
    let req = ReadEnvKeyReq {
        env_var: ENV_KEY_NAME.to_owned(),
    };
    let payload = encode(&req).ok()?;
    let response = host.call(services::ENV, "read_env_key", payload).await.ok()?;
    let parsed: ReadEnvKeyRes = decode(response).ok()?;
    parsed.value.and_then(non_empty_owned)
}

async fn fetch_usage_snapshot<H: Host>(
    host: &H,
    auth: &ResolvedAuth,
    checked_at_ms: u64,
) -> (UsageLimitSnapshot, bool) {
    let mut headers = BTreeMap::new();
    headers.insert("Authorization".to_owned(), format!("Bearer {}", auth.api_key));
    headers.insert("Accept".to_owned(), "application/json".to_owned());
    let http_req = HttpRequest {
        method: "GET".to_owned(),
        url: auth.url.clone(),
        headers,
        body: None,
        timeout_ms: Some(USAGE_TIMEOUT_MS),
    };
    let Ok(payload) = encode(&http_req) else {
        return (
            error_snapshot(checked_at_ms, "Could not encode OpenCode Go usage request."),
            false,
        );
    };
    let Ok(raw_resp) = host.call(services::HTTP, "request", payload).await else {
        return (
            error_snapshot(checked_at_ms, "Could not reach OpenCode Go usage API."),
            false,
        );
    };
    let Ok(resp) = decode::<HttpResponse>(raw_resp) else {
        return (
            error_snapshot(checked_at_ms, "Invalid response from HTTP client."),
            false,
        );
    };
    interpret_http_response(&resp, checked_at_ms)
}

fn interpret_http_response(resp: &HttpResponse, checked_at_ms: u64) -> (UsageLimitSnapshot, bool) {
    if resp.status == 401 {
        return (
            error_snapshot(checked_at_ms, "Invalid OpenCode Go API key."),
            false,
        );
    }
    if resp.status == 403 {
        let message = extract_error_message(&resp.body)
            .unwrap_or_else(|| "No active OpenCode Go subscription.".to_owned());
        return (error_snapshot(checked_at_ms, &message), false);
    }
    if resp.status >= 400 {
        let message = extract_error_message(&resp.body)
            .unwrap_or_else(|| format!("OpenCode Go usage request failed (HTTP {}).", resp.status));
        return (error_snapshot(checked_at_ms, &message), false);
    }
    parse_success_body(&resp.body, checked_at_ms)
}

fn parse_success_body(body: &str, checked_at_ms: u64) -> (UsageLimitSnapshot, bool) {
    let Ok(envelope) = serde_json::from_str::<GoUsageEnvelope>(body) else {
        return (
            error_snapshot(checked_at_ms, "Invalid OpenCode Go usage response."),
            false,
        );
    };
    let Some(buckets) = envelope.usage else {
        return (
            error_snapshot(checked_at_ms, "OpenCode Go usage payload missing usage object."),
            false,
        );
    };
    let mut windows = Vec::with_capacity(3);
    if let Some(rolling) = buckets.rolling {
        windows.push(map_window(
            "rolling",
            UsageWindowKind::Session,
            "5-hour rolling",
            ROLLING_WINDOW_MINS,
            rolling,
        ));
    }
    if let Some(weekly) = buckets.weekly {
        windows.push(map_window(
            "weekly",
            UsageWindowKind::Weekly,
            "Weekly",
            WEEKLY_WINDOW_MINS,
            weekly,
        ));
    }
    if let Some(monthly) = buckets.monthly {
        windows.push(map_window(
            "monthly",
            UsageWindowKind::Monthly,
            "Monthly",
            MONTHLY_WINDOW_MINS,
            monthly,
        ));
    }
    let snapshot = UsageLimitSnapshot {
        source_id: SOURCE_ID.to_owned(),
        source_label: SOURCE_LABEL.to_owned(),
        icon: Some(preset::ICON_SVG.to_owned()),
        host_id: HOST_ID.to_owned(),
        plan: None,
        banked_resets: None,
        checked_at_ms,
        windows,
        detail: None,
    };
    (snapshot, true)
}

fn map_window(
    id: &str,
    kind: UsageWindowKind,
    label: &str,
    window_duration_mins: u32,
    raw: GoUsageWindow,
) -> UsageLimitWindow {
    let fallback_pct = if raw.status.as_deref() == Some("rate-limited") {
        100.0
    } else {
        0.0
    };
    let used_percent = raw
        .percent
        .filter(|val| val.is_finite())
        .unwrap_or(fallback_pct)
        .clamp(0.0, 100.0);
    let resets_at_ms = raw.resets_at.as_deref().and_then(rfc3339::parse_ms);
    UsageLimitWindow {
        id: id.to_owned(),
        kind,
        label: label.to_owned(),
        used_percent,
        window_duration_mins: Some(window_duration_mins),
        resets_at_ms,
    }
}

fn error_snapshot(checked_at_ms: u64, detail: &str) -> UsageLimitSnapshot {
    UsageLimitSnapshot {
        source_id: SOURCE_ID.to_owned(),
        source_label: SOURCE_LABEL.to_owned(),
        icon: Some(preset::ICON_SVG.to_owned()),
        host_id: HOST_ID.to_owned(),
        plan: None,
        banked_resets: None,
        checked_at_ms,
        windows: Vec::new(),
        detail: Some(detail.to_owned()),
    }
}

fn extract_error_message(body: &str) -> Option<String> {
    let parsed: Value = serde_json::from_str(body).ok()?;
    let nested = parsed
        .pointer("/error/message")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(msg) = nested {
        return Some(msg.to_owned());
    }
    parsed
        .get("message")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn non_empty_owned(raw: String) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

fn key_fingerprint(key: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in key.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

fn cache_lock() -> &'static Mutex<Option<CachedSnapshot>> {
    CACHE.get_or_init(|| Mutex::new(None))
}

fn read_fresh_cache(url: &str, fingerprint: u64, now: u64) -> Option<UsageLimitSnapshot> {
    #[cfg(target_os = "wasi")]
    let generation = SYNC.get::<u64>("generation").ok()??;
    let guard = cache_lock().lock().unwrap_or_else(|e| e.into_inner());
    let entry = guard.as_ref()?;
    #[cfg(target_os = "wasi")]
    if entry.generation != Some(generation) {
        return None;
    }
    if entry.url == url
        && entry.key_fingerprint == fingerprint
        && now.saturating_sub(entry.fetched_at_ms) < CACHE_TTL_MS
    {
        Some(entry.snapshot.clone())
    } else {
        None
    }
}

fn write_cache_entry(entry: CachedSnapshot) {
    let mut guard = cache_lock().lock().unwrap_or_else(|e| e.into_inner());
    *guard = Some(entry);
}

pub(crate) fn clear_cache_entry() {
    #[cfg(target_os = "wasi")]
    let _ = SYNC.increment("generation", 0);
    let mut guard = cache_lock().lock().unwrap_or_else(|e| e.into_inner());
    *guard = None;
}

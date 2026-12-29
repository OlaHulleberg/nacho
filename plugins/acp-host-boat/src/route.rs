use std::collections::BTreeMap;

use nacho_boat_client::http::boat_json;
use nacho_boat_client::lease::now_epoch_ms;
use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::services;
use serde_json::{Value, json};

use crate::api::BoatAcpConfig;
use crate::host::{Host, HostError, call_json};
use crate::lease::{self, LeasePolicy, LeaseRunCtx};
use crate::provision::Identity;

pub(crate) const DEFAULT_PROBE_TIMEOUT_MS: u64 = 4_000;
const FAST_PROBE_WINDOW_MS: u64 = 2_500;
const FAST_PROBE_RETRY_MS: u64 = 150;
const FAST_PROBE_MAX_ATTEMPTS: u64 = 5;
const FAST_PROBE_ATTEMPT_TIMEOUT_MS: u64 = 1_500;
const VERIFY_ROUTE_WINDOW_MS: u64 = 20_000;
const VERIFY_ROUTE_RETRY_BASE_MS: u64 = 250;
const VERIFY_ROUTE_RETRY_MAX_MS: u64 = 1_500;
const VERIFY_ROUTE_REEXPOSE_AFTER_MS: u64 = 8_000;
const MAX_SNIPPET_CHARS: usize = 120;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ProbeOutcome {
    Matched(Identity),
    Unauthenticated,
    InvalidBody { snippet: String, is_json: bool },
    HttpStatus { status: u16, snippet: String },
    Transport(String),
    InvalidConfig,
}

impl ProbeOutcome {
    pub(crate) fn is_transient(&self) -> bool {
        match self {
            Self::Transport(_) => true,
            Self::HttpStatus { status, .. } => is_transient_http_status(*status),
            Self::InvalidBody { is_json: false, .. } => true,
            Self::Matched(_)
            | Self::Unauthenticated
            | Self::InvalidBody { is_json: true, .. }
            | Self::InvalidConfig => false,
        }
    }

    fn describe(&self) -> String {
        match self {
            Self::Matched(_) => "matched".to_owned(),
            Self::Unauthenticated => {
                "hosted proxy returned unauthenticated health (check proxy token or ingress Authorization forwarding)".to_owned()
            }
            Self::InvalidBody { snippet, .. } if snippet.is_empty() => {
                "hosted proxy returned an empty or invalid health body".to_owned()
            }
            Self::InvalidBody { snippet, .. } => {
                format!("hosted proxy returned an invalid health body: {snippet}")
            }
            Self::HttpStatus { status, snippet } if snippet.is_empty() => {
                format!("hosted route returned HTTP {status}")
            }
            Self::HttpStatus { status, snippet } => {
                format!("hosted route returned HTTP {status}: {snippet}")
            }
            Self::Transport(err) => format!("hosted route transport error: {err}"),
            Self::InvalidConfig => "invalid proxy token or hosted URL scheme".to_owned(),
        }
    }
}

pub(crate) struct VerifyRouteCtx<'a> {
    pub sandbox_id: &'a str,
    pub initial_url: String,
    pub expected: &'a Identity,
}

fn is_transient_http_status(status: u16) -> bool {
    matches!(
        status,
        404 | 408 | 425 | 429 | 500 | 502 | 503 | 504 | 520..=529
    )
}

fn compact_snippet(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_space = false;
    for ch in raw.trim().chars() {
        if ch.is_whitespace() || ch.is_control() {
            if !prev_space && !out.is_empty() {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
        if out.chars().count() >= MAX_SNIPPET_CHARS {
            break;
        }
    }
    out.trim_end().to_owned()
}

fn is_unauthenticated_health(raw: &str) -> bool {
    let Ok(val) = serde_json::from_str::<Value>(raw) else {
        return false;
    };
    val.get("ok").and_then(Value::as_bool) == Some(true)
        && val.get("proxy_api").and_then(Value::as_u64).is_some()
        && val.get("instance_generation").is_none()
}

fn classify_ok_body(body: &str) -> ProbeOutcome {
    if let Some(id) = Identity::parse(body) {
        return ProbeOutcome::Matched(id);
    }
    if is_unauthenticated_health(body) {
        return ProbeOutcome::Unauthenticated;
    }
    ProbeOutcome::InvalidBody {
        snippet: compact_snippet(body),
        is_json: serde_json::from_str::<Value>(body).is_ok(),
    }
}

pub(crate) async fn probe_url_detail<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    base_url: &str,
    timeout_ms: u64,
) -> ProbeOutcome {
    let token = cfg.proxy_token.trim();
    let local = base_url
        .strip_prefix("http://127.0.0.1:")
        .and_then(|s| s.split('/').next()?.parse::<u16>().ok())
        .is_some();
    if token.is_empty() || !(base_url.starts_with("https://") || local) {
        return ProbeOutcome::InvalidConfig;
    }
    let url = format!("{}/health", base_url.trim_end_matches('/'));
    let headers = BTreeMap::from([("authorization".to_owned(), format!("Bearer {token}"))]);
    let req = HttpRequest {
        method: "GET".to_owned(),
        url,
        headers,
        body: None,
        timeout_ms: Some(timeout_ms),
    };
    let resp = match call_json::<_, _, HttpResponse>(host, services::HTTP, "request", &req).await {
        Ok(resp) => resp,
        Err(err) => return ProbeOutcome::Transport(err.message),
    };
    if resp.status != 200 {
        return ProbeOutcome::HttpStatus {
            status: resp.status,
            snippet: compact_snippet(&resp.body),
        };
    }
    classify_ok_body(&resp.body)
}

pub(crate) async fn probe_url<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    base_url: &str,
) -> Option<Identity> {
    probe_url_with_timeout(host, cfg, base_url, DEFAULT_PROBE_TIMEOUT_MS).await
}

pub(crate) async fn probe_url_with_timeout<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    base_url: &str,
    timeout_ms: u64,
) -> Option<Identity> {
    match probe_url_detail(host, cfg, base_url, timeout_ms).await {
        ProbeOutcome::Matched(id) => Some(id),
        _ => None,
    }
}

pub(crate) async fn probe_cached_after_wake<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    base_url: &str,
    expected: &Identity,
    policy: &LeasePolicy,
) -> Option<Identity> {
    let started_ms = now_epoch_ms();
    let base_delay_ms = policy.ready_poll_interval_ms.clamp(1, FAST_PROBE_RETRY_MS);
    for attempt in 0..FAST_PROBE_MAX_ATTEMPTS {
        match probe_url_detail(host, cfg, base_url, FAST_PROBE_ATTEMPT_TIMEOUT_MS).await {
            ProbeOutcome::Matched(live) if &live == expected => return Some(live),
            outcome if !outcome.is_transient() => return None,
            _ => {}
        }
        let elapsed = now_epoch_ms().saturating_sub(started_ms);
        if attempt + 1 >= FAST_PROBE_MAX_ATTEMPTS || elapsed >= FAST_PROBE_WINDOW_MS {
            return None;
        }
        let remaining = FAST_PROBE_WINDOW_MS.saturating_sub(elapsed);
        let delay = lease::poll_backoff_ms(base_delay_ms, attempt).min(remaining);
        lease::sleep_ms(delay).await;
    }
    None
}

pub(crate) async fn expose_proxy_port<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    sandbox_id: &str,
) -> Result<String, HostError> {
    let path = format!("/sandboxes/{sandbox_id}/host");
    let body = json!({
        "port": cfg.proxy_port,
        "public": true,
        "localhost": true,
        "title": "Nacho ACP Proxy",
    });
    let res = boat_json(host, cfg, "POST", &path, Some(body)).await?;
    res.get("url")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| HostError::new("boat_acp", "Boat /host did not return an HTTPS url"))
}

pub(crate) async fn verify_hosted_route<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    ctx: VerifyRouteCtx<'_>,
    lease_ctx: &mut LeaseRunCtx<'_>,
) -> Result<String, HostError> {
    let policy = *lease_ctx.policy;
    lease::run_with_lease_renewal(
        host,
        cfg,
        lease_ctx,
        poll_verified_route(host, cfg, ctx, policy),
    )
    .await
}

async fn poll_verified_route<H: Host>(
    host: &H,
    cfg: &BoatAcpConfig,
    ctx: VerifyRouteCtx<'_>,
    policy: LeasePolicy,
) -> Result<String, HostError> {
    let started_ms = now_epoch_ms();
    let window_ms = policy.ready_timeout_ms.clamp(1, VERIFY_ROUTE_WINDOW_MS);
    let base_delay_ms = policy
        .ready_poll_interval_ms
        .clamp(1, VERIFY_ROUTE_RETRY_BASE_MS);
    let reexpose_after_ms = (window_ms / 2).min(VERIFY_ROUTE_REEXPOSE_AFTER_MS);
    let mut hosted_url = ctx.initial_url;
    let mut reexposed = false;
    let mut attempt = 0_u64;
    loop {
        let outcome = probe_url_detail(host, cfg, &hosted_url, DEFAULT_PROBE_TIMEOUT_MS).await;
        let elapsed = now_epoch_ms().saturating_sub(started_ms);
        match outcome {
            ProbeOutcome::Matched(live) if &live == ctx.expected => return Ok(hosted_url),
            ProbeOutcome::Matched(live) => {
                return Err(route_mismatch_error(ctx.expected, &live));
            }
            other if !other.is_transient() || elapsed >= window_ms => {
                return Err(route_probe_error(&other, attempt + 1, elapsed));
            }
            _ => {}
        }
        if !reexposed && elapsed >= reexpose_after_ms {
            reexposed = true;
            if let Ok(fresh_url) = expose_proxy_port(host, cfg, ctx.sandbox_id).await {
                hosted_url = fresh_url;
            }
            attempt = attempt.saturating_add(1);
            continue;
        }
        let remaining = window_ms.saturating_sub(elapsed);
        let delay = verify_backoff_ms(base_delay_ms, attempt).min(remaining);
        lease::sleep_ms(delay).await;
        attempt = attempt.saturating_add(1);
    }
}

fn verify_backoff_ms(base_ms: u64, attempt: u64) -> u64 {
    let scaled = match attempt {
        0 => base_ms,
        1 => base_ms.saturating_mul(2),
        2 => base_ms.saturating_mul(4),
        _ => base_ms.saturating_mul(6),
    };
    scaled.clamp(base_ms.max(1), VERIFY_ROUTE_RETRY_MAX_MS)
}

fn route_mismatch_error(expected: &Identity, live: &Identity) -> HostError {
    HostError::new(
        "boat_acp_route",
        format!(
            "Hosted proxy identity did not match authenticated loopback health ({})",
            expected.mismatch_summary(live)
        ),
    )
}

fn route_probe_error(outcome: &ProbeOutcome, attempts: u64, elapsed_ms: u64) -> HostError {
    let detail = outcome.describe();
    let msg = if attempts > 1 {
        format!(
            "Hosted proxy route verification failed after {attempts} attempts ({elapsed_ms}ms): {detail}"
        )
    } else {
        format!("Hosted proxy route verification failed: {detail}")
    };
    HostError::new("boat_acp_route", msg)
}

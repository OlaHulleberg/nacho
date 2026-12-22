#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use std::collections::BTreeMap;
use std::sync::Mutex;

use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::llm::ModelConfig;
use nacho_contracts::providers::{ReadEnvKeyReq, ReadEnvKeyRes, ResolveModelRes};
use nacho_contracts::services;
use nacho_contracts::usage::{
    READ_USAGE_LIMITS_METHOD, UsageLimitWindow, UsageLimitsRes, UsageWindowKind,
};
use serde_json::{Value, json};

use crate::api;
use crate::host::{Host, HostError, HostFuture};
use crate::manifest::{HOST_ID, SOURCE_ID, SOURCE_LABEL, USAGE_LIMITS_SERVICE};
use crate::preset;
use crate::rfc3339;
use crate::tests::block_on;
use crate::usage;

static TEST_LOCK: Mutex<()> = Mutex::new(());

struct UsageFakeHost {
    stored_key: Mutex<Option<String>>,
    base_url: Mutex<Option<String>>,
    env_key: Mutex<Option<String>>,
    http_response: Mutex<Result<HttpResponse, HostError>>,
    http_requests: Mutex<Vec<HttpRequest>>,
}

impl UsageFakeHost {
    fn new() -> Self {
        Self {
            stored_key: Mutex::new(None),
            base_url: Mutex::new(None),
            env_key: Mutex::new(None),
            http_response: Mutex::new(Ok(HttpResponse {
                status: 200,
                headers: BTreeMap::new(),
                body: String::new(),
            })),
            http_requests: Mutex::new(Vec::new()),
        }
    }

    fn set_stored(&self, key: Option<&str>, base_url: Option<&str>) {
        *self.stored_key.lock().unwrap() = key.map(str::to_owned);
        *self.base_url.lock().unwrap() = base_url.map(str::to_owned);
    }

    fn set_env(&self, key: Option<&str>) {
        *self.env_key.lock().unwrap() = key.map(str::to_owned);
    }

    fn set_http(&self, status: u16, body: &str) {
        *self.http_response.lock().unwrap() = Ok(HttpResponse {
            status,
            headers: BTreeMap::new(),
            body: body.to_owned(),
        });
    }

    fn set_http_error(&self, msg: &str) {
        *self.http_response.lock().unwrap() = Err(HostError::new("network", msg));
    }

    fn http_requests(&self) -> Vec<HttpRequest> {
        self.http_requests.lock().unwrap().clone()
    }
}

impl Host for UsageFakeHost {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        let out = match (service, method) {
            (services::PROVIDERS, "resolve_model") => {
                let api_key = self.stored_key.lock().unwrap().clone();
                let base_url = self.base_url.lock().unwrap().clone();
                let ready = api_key.is_some();
                let res = ResolveModelRes {
                    config: ModelConfig {
                        provider: "service.provider.opencode-go".to_owned(),
                        model: "glm-5.3".to_owned(),
                        base_url,
                        api_key,
                        max_tokens: None,
                        reasoning_effort: None,
                        reasoning_effort_value: None,
                        permission_mode: None,
                        account_id: None,
                    },
                    provider_label: SOURCE_LABEL.to_owned(),
                    supports_audio: Some(false),
                    supports_vision: false,
                    context_window: None,
                    ready,
                };
                Ok(serde_json::to_value(res).unwrap())
            }
            (services::ENV, "read_env_key") => {
                let req: ReadEnvKeyReq = serde_json::from_value(input).unwrap();
                let value = if req.env_var == "OPENCODE_API_KEY" {
                    self.env_key.lock().unwrap().clone()
                } else {
                    None
                };
                Ok(serde_json::to_value(ReadEnvKeyRes { value }).unwrap())
            }
            (services::HTTP, "request") => {
                let req: HttpRequest = serde_json::from_value(input).unwrap();
                self.http_requests.lock().unwrap().push(req);
                match self.http_response.lock().unwrap().clone() {
                    Ok(resp) => Ok(serde_json::to_value(resp).unwrap()),
                    Err(err) => Err(err),
                }
            }
            _ => Err(HostError::new("unavailable", "unexpected service")),
        };
        Box::pin(async move { out })
    }
}

fn documented_payload() -> &'static str {
    r#"{
        "usage": {
            "rolling": { "status": "ok", "percent": 30, "resetsAt": "2026-11-21T15:00:00.000Z" },
            "weekly":  { "status": "rate-limited", "percent": 100, "resetsAt": "2026-11-23T00:00:00.000Z" },
            "monthly": { "status": "ok", "percent": 50, "resetsAt": "2026-12-01T00:00:00.000Z" }
        }
    }"#
}

#[test]
fn rfc3339_parses_utc_offsets_fractional_and_rejects_invalid() {
    assert_eq!(rfc3339::parse_ms("1970-01-01T00:00:00.000Z"), Some(0));
    assert_eq!(rfc3339::parse_ms("2026-11-21T15:00:00.000Z"), Some(1_795_273_200_000));
    assert_eq!(rfc3339::parse_ms("2026-11-21T16:00:00+01:00"), Some(1_795_273_200_000));
    assert_eq!(rfc3339::parse_ms("2026-11-21T15:00:00.5Z"), Some(1_795_273_200_500));
    assert_eq!(rfc3339::parse_ms("2024-02-29T00:00:00Z"), Some(1_709_164_800_000));
    assert_eq!(rfc3339::parse_ms("2026-02-29T00:00:00Z"), None);
    assert_eq!(rfc3339::parse_ms("2026-11-21T15:00:00+a\u{00e9}x"), None);
    assert_eq!(rfc3339::parse_ms("2026-11-21T15:00:00++1:00"), None);
    assert_eq!(rfc3339::parse_ms("not-a-timestamp"), None);
    assert_eq!(rfc3339::parse_ms("2026-13-01T00:00:00Z"), None);
}

#[test]
fn unconfigured_key_returns_empty_snapshots_without_http() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    usage::clear_cache_entry();
    let host = UsageFakeHost::new();
    let raw = block_on(api::dispatch(
        &host,
        USAGE_LIMITS_SERVICE,
        READ_USAGE_LIMITS_METHOD,
        Value::Null,
    ))
    .unwrap();
    let res: UsageLimitsRes = serde_json::from_value(raw).unwrap();
    assert!(res.snapshots.is_empty());
    assert!(host.http_requests().is_empty());
}

fn fetch_usage(host: &UsageFakeHost, payload: Value) -> UsageLimitsRes {
    let raw = block_on(api::dispatch(
        host,
        USAGE_LIMITS_SERVICE,
        READ_USAGE_LIMITS_METHOD,
        payload,
    ))
    .unwrap();
    serde_json::from_value(raw).unwrap()
}

fn assert_documented_windows(snap: &nacho_contracts::usage::UsageLimitSnapshot) {
    let expected = vec![
        UsageLimitWindow {
            id: "rolling".to_owned(),
            kind: UsageWindowKind::Session,
            label: "5-hour rolling".to_owned(),
            used_percent: 30.0,
            window_duration_mins: Some(300),
            resets_at_ms: Some(1_795_273_200_000),
        },
        UsageLimitWindow {
            id: "weekly".to_owned(),
            kind: UsageWindowKind::Weekly,
            label: "Weekly".to_owned(),
            used_percent: 100.0,
            window_duration_mins: Some(10_080),
            resets_at_ms: Some(1_795_392_000_000),
        },
        UsageLimitWindow {
            id: "monthly".to_owned(),
            kind: UsageWindowKind::Monthly,
            label: "Monthly".to_owned(),
            used_percent: 50.0,
            window_duration_mins: Some(43_200),
            resets_at_ms: Some(1_796_083_200_000),
        },
    ];
    assert_eq!(snap.windows, expected);
}

#[test]
fn parses_official_documented_usage_schema_and_respects_cache_and_force() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    usage::clear_cache_entry();
    let host = UsageFakeHost::new();
    host.set_stored(Some("secret-go-key-123"), Some(preset::OPENAI_BASE_URL));
    host.set_http(200, documented_payload());

    let res = fetch_usage(&host, json!({ "force": false }));
    assert_eq!(res.snapshots.len(), 1);
    let snap = &res.snapshots[0];
    assert_eq!(
        (
            snap.source_id.as_str(),
            snap.source_label.as_str(),
            snap.icon.as_deref(),
            snap.host_id.as_str(),
            snap.detail.as_deref(),
        ),
        (SOURCE_ID, SOURCE_LABEL, Some(preset::ICON_SVG), HOST_ID, None)
    );
    assert!(snap.checked_at_ms > 0);
    assert_documented_windows(snap);

    let reqs = host.http_requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(
        (
            reqs[0].method.as_str(),
            reqs[0].url.as_str(),
            reqs[0].headers.get("Authorization").map(String::as_str),
            reqs[0].headers.get("Accept").map(String::as_str),
        ),
        (
            "GET",
            "https://opencode.ai/inference/go/v1/usage",
            Some("Bearer secret-go-key-123"),
            Some("application/json"),
        )
    );

    assert_eq!(fetch_usage(&host, json!({ "force": false })).snapshots.len(), 1);
    assert_eq!(host.http_requests().len(), 1);
    assert_eq!(fetch_usage(&host, json!({ "force": true })).snapshots.len(), 1);
    assert_eq!(host.http_requests().len(), 2);

    host.set_http(
        401,
        r#"{"type":"error","error":{"type":"AuthError","message":"Unauthorized"}}"#,
    );
    let err = fetch_usage(&host, json!({ "force": true }));
    assert!(err.snapshots[0].windows.is_empty());
    assert_eq!(host.http_requests().len(), 3);
    let after_err = fetch_usage(&host, json!({ "force": false }));
    assert!(after_err.snapshots[0].windows.is_empty());
    assert_eq!(host.http_requests().len(), 4);
}

#[test]
fn falls_back_to_env_key_and_handles_auth_subscription_and_network_errors_without_leaking_key() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    usage::clear_cache_entry();
    let host = UsageFakeHost::new();
    let secret = "super-secret-env-key-do-not-leak";
    host.set_env(Some(secret));

    host.set_http(
        401,
        r#"{"type":"error","error":{"type":"AuthError","message":"Unauthorized"}}"#,
    );
    let r401: UsageLimitsRes = serde_json::from_value(
        block_on(api::dispatch(
            &host,
            USAGE_LIMITS_SERVICE,
            READ_USAGE_LIMITS_METHOD,
            json!({ "force": true }),
        ))
        .unwrap(),
    )
    .unwrap();
    assert_eq!(r401.snapshots.len(), 1);
    assert!(r401.snapshots[0].windows.is_empty());
    assert_eq!(
        r401.snapshots[0].detail.as_deref(),
        Some("Invalid OpenCode Go API key.")
    );
    assert!(!serde_json::to_string(&r401).unwrap().contains(secret));

    host.set_http(
        403,
        r#"{"type":"error","error":{"type":"SubscriptionError","message":"No active OpenCode Go subscription"}}"#,
    );
    let r403: UsageLimitsRes = serde_json::from_value(
        block_on(api::dispatch(
            &host,
            USAGE_LIMITS_SERVICE,
            READ_USAGE_LIMITS_METHOD,
            json!({ "force": true }),
        ))
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        r403.snapshots[0].detail.as_deref(),
        Some("No active OpenCode Go subscription")
    );
    assert!(!serde_json::to_string(&r403).unwrap().contains(secret));

    host.set_http_error("connection refused");
    let rnet: UsageLimitsRes = serde_json::from_value(
        block_on(api::dispatch(
            &host,
            USAGE_LIMITS_SERVICE,
            READ_USAGE_LIMITS_METHOD,
            json!({ "force": true }),
        ))
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        rnet.snapshots[0].detail.as_deref(),
        Some("Could not reach OpenCode Go usage API.")
    );
    assert!(!serde_json::to_string(&rnet).unwrap().contains(secret));

    let skipped: UsageLimitsRes = serde_json::from_value(
        block_on(api::dispatch(
            &host,
            USAGE_LIMITS_SERVICE,
            READ_USAGE_LIMITS_METHOD,
            json!({ "harness_id": "other-provider", "force": true }),
        ))
        .unwrap(),
    )
    .unwrap();
    assert!(skipped.snapshots.is_empty());
    assert_eq!(host.http_requests().len(), 3);
}

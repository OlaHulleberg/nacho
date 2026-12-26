#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use std::collections::BTreeMap;
use std::sync::Mutex;

use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::llm::ModelConfig;
use nacho_contracts::providers::{ReadEnvKeyReq, ReadEnvKeyRes, ResolveModelRes};
use nacho_contracts::services;
use nacho_contracts::usage::{READ_USAGE_LIMITS_METHOD, UsageLimitsRes};
use serde_json::{Value, json};

use crate::api;
use crate::host::{Host, HostError, HostFuture};
use crate::manifest::{SOURCE_LABEL, USAGE_LIMITS_SERVICE};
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
                        service_tier: None,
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

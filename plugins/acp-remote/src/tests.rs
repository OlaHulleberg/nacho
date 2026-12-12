#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::Mutex;

use nacho_contracts::acp_remote::{
    AcpHarnessLaunchSpec, AcpHarnessProfile, AcpHostEndpoint, AcpProtocol, AcpProxyTurnReq,
    AcpRemoteConfig, AcpStaticEndpointConfig, RegisterAcpHarnessReq,
};
use nacho_contracts::agent::{ExternalTurnReq, ExternalTurnRes, PreTurnPayload};
use nacho_contracts::http::{HttpResponse, HttpStreamReq, SseDeltaExtractor};
use nacho_contracts::llm::ModelConfig;
use nacho_contracts::services;
use nacho_contracts::storage::{
    KvDeleteReq, KvEntry, KvGetReq, KvGetRes, KvListReq, KvListRes, KvPutReq,
};
use nacho_contracts::topics;
use serde_json::Value;

use crate::api;
use crate::host::{Host, HostError, HostFuture, block_on, encode};
use crate::manifest::{MCP_TOKENS_NAMESPACE, PROVIDER_ID};

#[derive(Default)]
struct FakeHost {
    kv: Mutex<BTreeMap<(String, String), Value>>,
    emitted: Mutex<Vec<String>>,
    last_proxy_req: Mutex<Option<AcpProxyTurnReq>>,
    last_headers: Mutex<BTreeMap<String, String>>,
    last_extractor: Mutex<Option<SseDeltaExtractor>>,
    mcp_token_seen_in_kv: Mutex<bool>,
    ensure_refresh_flags: Mutex<Vec<bool>>,
    fail_stale_proxy_once: Mutex<bool>,
    models_response: Mutex<Option<HttpResponse>>,
    auth_response: Mutex<Option<HttpResponse>>,
}

impl FakeHost {
    fn handle_storage(&self, method: &str, input: Value) -> Result<Value, HostError> {
        match method {
            "kv_get" => {
                let req: KvGetReq = serde_json::from_value(input).unwrap();
                let value = self
                    .kv
                    .lock()
                    .unwrap()
                    .get(&(req.namespace, req.key))
                    .cloned();
                encode(&KvGetRes { value })
            }
            "kv_put" => {
                let req: KvPutReq = serde_json::from_value(input).unwrap();
                self.kv
                    .lock()
                    .unwrap()
                    .insert((req.namespace, req.key), req.value);
                Ok(Value::Null)
            }
            "kv_delete" => {
                let req: KvDeleteReq = serde_json::from_value(input).unwrap();
                self.kv.lock().unwrap().remove(&(req.namespace, req.key));
                Ok(Value::Null)
            }
            "kv_list" => {
                let req: KvListReq = serde_json::from_value(input).unwrap();
                let entries = self
                    .kv
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|((ns, k), _)| ns == &req.namespace && k.starts_with(&req.prefix))
                    .map(|((_, k), v)| KvEntry {
                        key: k.clone(),
                        value: v.clone(),
                    })
                    .collect();
                encode(&KvListRes { entries })
            }
            other => Err(HostError::new("unknown_method", other)),
        }
    }

    fn handle_http_request(&self, input: Value) -> Result<Value, HostError> {
        let req: nacho_contracts::http::HttpRequest = serde_json::from_value(input).unwrap();
        if req.url.starts_with("https://stale.example.com") {
            let mut fail = self.fail_stale_proxy_once.lock().unwrap();
            if *fail {
                *fail = false;
                return encode(&HttpResponse {
                    status: 503,
                    headers: BTreeMap::new(),
                    body: "archived".to_owned(),
                });
            }
        }
        if req.url.ends_with("/v1/models") {
            if let Some(resp) = self.models_response.lock().unwrap().clone() {
                return encode(&resp);
            }
            return encode(&HttpResponse {
                status: 200,
                headers: BTreeMap::new(),
                body: serde_json::json!({ "models": [] }).to_string(),
            });
        }
        if req.url.contains("/v1/auth/")
            && let Some(resp) = self.auth_response.lock().unwrap().clone()
        {
            return encode(&resp);
        }
        encode(&HttpResponse {
            status: 200,
            headers: BTreeMap::new(),
            body: serde_json::json!({
                "harness_id": "demo-cli",
                "host_id": "",
                "installed": true,
                "integrations": [],
                "detail": "Installed"
            })
            .to_string(),
        })
    }

    fn handle_stream(&self, input: Value) -> Result<Value, HostError> {
        let req: HttpStreamReq = serde_json::from_value(input).unwrap();
        *self.last_headers.lock().unwrap() = req.headers;
        *self.last_extractor.lock().unwrap() = req.delta_extractor;
        let parsed: AcpProxyTurnReq =
            serde_json::from_str(req.body.as_deref().unwrap_or("{}")).unwrap();
        if let Some(mcp) = &parsed.mcp {
            let exists = self
                .kv
                .lock()
                .unwrap()
                .contains_key(&(MCP_TOKENS_NAMESPACE.to_owned(), mcp.token.clone()));
            *self.mcp_token_seen_in_kv.lock().unwrap() = exists;
        }
        *self.last_proxy_req.lock().unwrap() = Some(parsed);
        let sse = concat!(
            ": keepalive\n\n",
            "data: {\"type\":\"thinking\",\"detail\":\"planning\"}\n\n",
            "data: {\"type\":\"delta\",\"text\":\"Hello \"}\n\n",
            "data: {\"type\":\"delta\",\"text\":\"world\"}\n\n",
            "data: {\"type\":\"done\",\"answer\":\"Hello world\",\"external_session_id\":\"ext-77\"}\n\n"
        );
        encode(&HttpResponse {
            status: 200,
            headers: BTreeMap::new(),
            body: sse.to_owned(),
        })
    }
}

impl Host for FakeHost {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        let out = match (service, method) {
            (services::STORAGE, _) => self.handle_storage(method, input),
            (services::HTTP, "request_stream") => self.handle_stream(input),
            (services::HTTP, "request") => self.handle_http_request(input),
            ("service.acp_host.custom", "ensure_endpoint") => {
                let force = input
                    .get("force_refresh")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                self.ensure_refresh_flags.lock().unwrap().push(force);
                let url = if force {
                    "https://fresh.example.com"
                } else {
                    "https://stale.example.com"
                };
                encode(&AcpHostEndpoint {
                    host_id: "custom".to_owned(),
                    endpoint_url: url.to_owned(),
                    headers: BTreeMap::from([(
                        "authorization".to_owned(),
                        "Bearer custom".to_owned(),
                    )]),
                    ephemeral: true,
                })
            }
            ("service.ui.shell" | services::PROVIDERS, _) => Ok(Value::Null),
            _ => Err(HostError::new("service_not_found", service)),
        };
        Box::pin(async move { out })
    }

    fn emit<'a>(&'a self, topic: &'a str, _data: Value) -> HostFuture<'a, Result<(), HostError>> {
        self.emitted.lock().unwrap().push(topic.to_owned());
        Box::pin(async { Ok(()) })
    }
}

#[test]
fn intercepts_acp_remote_provider_turns_only() {
    let matching = PreTurnPayload {
        session_id: "s1".to_owned(),
        turn_id: 1,
        model_config: ModelConfig {
            provider: PROVIDER_ID.to_owned(),
            model: "claude".to_owned(),
            api_key: None,
            base_url: None,
            account_id: None,
            max_tokens: None,
            reasoning_effort: None,
            permission_mode: None,
        },
        external_loop_service: None,
        abort_reason: None,
    };
    let out: PreTurnPayload =
        serde_json::from_value(api::intercept_pre_turn(encode(&matching).unwrap()).unwrap())
            .unwrap();
    assert_eq!(
        out.external_loop_service.as_deref(),
        Some(services::ACP_REMOTE)
    );
}

fn sample_http_config() -> AcpRemoteConfig {
    AcpRemoteConfig {
        active_host_id: "http".to_owned(),
        idle_timeout_secs: 600,
        mcp_public_base_url: Some("https://worker.example.com".to_owned()),
        static_http: AcpStaticEndpointConfig {
            endpoint_url: "https://acp.example.com".to_owned(),
            bearer_token: "proxy-secret".to_owned(),
            extra_headers: BTreeMap::from([(
                "CF-Access-Client-Id".to_owned(),
                "cid-123".to_owned(),
            )]),
        },
        disabled_hosts: Vec::new(),
        disabled_harnesses: Vec::new(),
        custom_harnesses: Vec::new(),
    }
}

fn sample_harness() -> AcpHarnessProfile {
    AcpHarnessProfile {
        id: "demo-cli".to_owned(),
        plugin_id: Some("plugin.demo-cli".to_owned()),
        label: "Demo CLI".to_owned(),
        icon: None,
        description: "Pluggable test harness".to_owned(),
        command: "demo-cli".to_owned(),
        args: Vec::new(),
        protocol: AcpProtocol::AcpStdio,
        priority: 80,
        disable_default_tools: true,
        enabled: true,
        launch: AcpHarnessLaunchSpec::default(),
        auth: None,
        models: Vec::new(),
        model_labels: BTreeMap::new(),
        model_flag: None,
        model_reasoning_levels: BTreeMap::new(),
    }
}

fn setup_configured_host() -> FakeHost {
    let host = FakeHost::default();
    block_on(api::dispatch(
        &host,
        services::ACP_REMOTE,
        "register_harness",
        encode(&RegisterAcpHarnessReq {
            harness: sample_harness(),
        })
        .unwrap(),
    ))
    .unwrap();
    block_on(api::dispatch(
        &host,
        services::ACP_REMOTE,
        "set_config",
        encode(&sample_http_config()).unwrap(),
    ))
    .unwrap();
    host
}

fn sample_turn() -> ExternalTurnReq {
    ExternalTurnReq {
        session_id: "sess-42".to_owned(),
        turn_id: 3,
        prompt: "inspect repo".to_owned(),
        images: Vec::new(),
        system_prompt: Some("sys".to_owned()),
        fresh: true,
        model_config: ModelConfig {
            provider: PROVIDER_ID.to_owned(),
            model: "demo-cli".to_owned(),
            api_key: None,
            base_url: None,
            account_id: None,
            max_tokens: None,
            reasoning_effort: None,
            permission_mode: None,
        },
    }
}

#[test]
fn runs_external_turn_mints_revokes_mcp_token_and_persists_resume_id() {
    let host = setup_configured_host();
    let turn = sample_turn();
    let res: ExternalTurnRes = serde_json::from_value(
        block_on(api::dispatch(
            &host,
            services::ACP_REMOTE,
            "run_external_turn",
            encode(&turn).unwrap(),
        ))
        .unwrap(),
    )
    .unwrap();
    assert_eq!(res.answer, "Hello world");
    assert!(*host.mcp_token_seen_in_kv.lock().unwrap());
    let mcp = host.last_proxy_req.lock().unwrap().clone().unwrap().mcp.unwrap();
    assert_eq!(mcp.url, "https://worker.example.com/sessions/sess-42/mcp");
    assert!(mcp.token.starts_with("nmcp_"));
    assert!(!host.kv.lock().unwrap().contains_key(&(MCP_TOKENS_NAMESPACE.to_owned(), mcp.token)));
    assert_eq!(
        host.last_headers.lock().unwrap().get("CF-Access-Client-Id").map(String::as_str),
        Some("cid-123")
    );
    assert_stream_extractor_and_events(&host);

    let follow_up = ExternalTurnReq {
        fresh: false,
        turn_id: 4,
        prompt: "follow up".to_owned(),
        ..turn
    };
    let _ = block_on(api::dispatch(
        &host,
        services::ACP_REMOTE,
        "run_external_turn",
        encode(&follow_up).unwrap(),
    ))
    .unwrap();
    assert_eq!(
        host.last_proxy_req
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|r| r.external_session_id.as_deref()),
        Some("ext-77")
    );
}

fn assert_stream_extractor_and_events(host: &FakeHost) {
    let extractor = host.last_extractor.lock().unwrap().clone().unwrap();
    assert_eq!(
        extractor.extract_line("data: {\"type\":\"delta\",\"text\":\"Hello \"}"),
        Some("Hello ".to_owned())
    );
    assert_eq!(
        extractor.extract_line("data: {\"type\":\"thinking\",\"detail\":\"plan\"}"),
        None
    );
    let emitted = host.emitted.lock().unwrap();
    assert!(emitted.iter().all(|t| t != topics::AGENT_DELTA));
    assert!(emitted.iter().any(|t| t == topics::AGENT_THINKING));
}

#[test]
fn proxy_json_auto_repairs_stale_endpoint_with_force_refresh() {
    use nacho_contracts::acp_remote::{
        AcpHarnessAuthReq, AcpHarnessIntegrations, AcpHostDescriptor, AcpHostKind,
        AcpHostReadiness, RegisterAcpHostReq,
    };

    let host = setup_configured_host();
    block_on(api::dispatch(
        &host,
        services::ACP_REMOTE,
        "register_host",
        encode(&RegisterAcpHostReq {
            host: AcpHostDescriptor {
                id: "custom".to_owned(),
                plugin_id: "plugin.custom".to_owned(),
                service: "service.acp_host.custom".to_owned(),
                label: "Custom Ephemeral".to_owned(),
                icon: "cloud".to_owned(),
                description: "On-demand test host".to_owned(),
                connection_id: None,
                kind: AcpHostKind::OnDemand,
                priority: 50,
                enabled: true,
                readiness: AcpHostReadiness::Ready,
                status_detail: None,
                config_fields: Vec::new(),
                actions: Vec::new(),
            },
        })
        .unwrap(),
    ))
    .unwrap();
    let mut cfg = sample_http_config();
    cfg.active_host_id = "custom".to_owned();
    block_on(api::dispatch(
        &host,
        services::ACP_REMOTE,
        "set_config",
        encode(&cfg).unwrap(),
    ))
    .unwrap();
    *host.fail_stale_proxy_once.lock().unwrap() = true;
    let res: AcpHarnessIntegrations = serde_json::from_value(
        block_on(api::dispatch(
            &host,
            services::ACP_REMOTE,
            "list_integrations",
            encode(&AcpHarnessAuthReq {
                harness_id: "demo-cli".to_owned(),
            })
            .unwrap(),
        ))
        .unwrap(),
    )
    .unwrap();
    assert!(res.installed);
    assert_eq!(res.host_id, "custom");
    assert_eq!(*host.ensure_refresh_flags.lock().unwrap(), vec![false, true]);
}

#[test]
fn list_models_rpc_fetches_fresh_catalog_and_persists_to_discovered_models() {
    use nacho_contracts::acp_remote::AcpDiscoveredCatalog;

    let host = setup_configured_host();
    *host.models_response.lock().unwrap() = Some(HttpResponse {
        status: 200,
        headers: BTreeMap::new(),
        body: serde_json::json!({
            "models": [
                { "id": "fresh-model-2", "label": "Fresh Model 2", "reasoning_levels": ["high"] }
            ]
        })
        .to_string(),
    });
    let value = block_on(api::dispatch(
        &host,
        services::ACP_REMOTE,
        "list_models",
        serde_json::json!({ "provider_id": "acp_demo-cli", "protocol": "acp:demo-cli" }),
    ))
    .unwrap();
    assert_eq!(value["models"], serde_json::json!(["fresh-model-2"]));
    assert_eq!(
        value["model_labels"]["fresh-model-2"],
        serde_json::json!("Fresh Model 2")
    );
    let cached: AcpDiscoveredCatalog = serde_json::from_value(
        host.kv
            .lock()
            .unwrap()
            .get(&(
                crate::manifest::NAMESPACE.to_owned(),
                "discovered_models:http:demo-cli".to_owned(),
            ))
            .cloned()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(cached.models.len(), 1);
    assert_eq!(cached.models[0].id, "fresh-model-2");

    let for_host = block_on(crate::models::load_cached_for_host(&host, "http"));
    assert_eq!(for_host["demo-cli"].models[0].id, "fresh-model-2");
}

fn single_model_catalog(
    id: &str,
    label: &str,
) -> nacho_contracts::acp_remote::AcpDiscoveredCatalog {
    use nacho_contracts::acp_remote::{AcpDiscoveredCatalog, AcpDiscoveredModel};
    AcpDiscoveredCatalog {
        models: vec![AcpDiscoveredModel {
            id: id.to_owned(),
            label: label.to_owned(),
            reasoning_levels: Vec::new(),
        }],
        ..AcpDiscoveredCatalog::default()
    }
}

#[test]
fn per_harness_model_cache_isolates_writes_and_overrides_legacy_map() {
    let host = setup_configured_host();
    let legacy = BTreeMap::from([
        ("http:codex".to_owned(), single_model_catalog("gpt-6.2-sol", "GPT-6.2-Sol")),
        ("http:claude".to_owned(), single_model_catalog("claude-old", "Claude Old")),
    ]);
    block_on(crate::store::put(
        &host,
        crate::manifest::NAMESPACE,
        "discovered_models",
        &legacy,
    ))
    .unwrap();
    block_on(crate::models::save_cached_catalog(
        &host,
        "http",
        "codex",
        &single_model_catalog("gpt-6.3-astra", "GPT-6.3-Astra"),
    ))
    .unwrap();

    let loaded = block_on(crate::models::load_cached_for_host(&host, "http"));
    assert_eq!(loaded["codex"].models[0].id, "gpt-6.3-astra");
    assert_eq!(loaded["claude"].models[0].id, "claude-old");
    assert_eq!(
        block_on(crate::models::load_cached_catalog(&host, "http", "codex"))
            .unwrap()
            .models[0]
            .id,
        "gpt-6.3-astra"
    );
    assert_eq!(
        block_on(crate::models::load_cached_catalog(&host, "http", "claude"))
            .unwrap()
            .models[0]
            .id,
        "claude-old"
    );
}

#[test]
fn auth_transition_to_signed_in_clears_stale_cache_when_discovery_fails() {
    use nacho_contracts::acp_remote::{
        AcpAuthState, AcpAuthStatus, AcpDiscoveredCatalog, AcpDiscoveredModel, AcpHarnessAuthReq,
    };

    let host = setup_configured_host();
    let stale = AcpDiscoveredCatalog {
        models: vec![AcpDiscoveredModel {
            id: "stale-old-model".to_owned(),
            label: "Stale".to_owned(),
            reasoning_levels: Vec::new(),
        }],
        model_config_id: None,
        thought_config_id: None,
        mode_config_id: None,
        available_modes: Vec::new(),
    };
    block_on(crate::models::save_cached_catalog(
        &host,
        "http",
        "demo-cli",
        &stale,
    ))
    .unwrap();
    *host.auth_response.lock().unwrap() = Some(HttpResponse {
        status: 200,
        headers: BTreeMap::new(),
        body: serde_json::to_string(&AcpAuthStatus {
            harness_id: "demo-cli".to_owned(),
            host_id: "http".to_owned(),
            state: AcpAuthState::SignedIn,
            identity: Some("tester".to_owned()),
            detail: None,
            checked_at_ms: None,
        })
        .unwrap(),
    });
    *host.models_response.lock().unwrap() = Some(HttpResponse {
        status: 500,
        headers: BTreeMap::new(),
        body: serde_json::json!({ "error": "temporary outage" }).to_string(),
    });

    let _ = block_on(api::dispatch(
        &host,
        services::ACP_REMOTE,
        "auth_status",
        encode(&AcpHarnessAuthReq {
            harness_id: "demo-cli".to_owned(),
        })
        .unwrap(),
    ))
    .unwrap();
    let after = block_on(crate::models::load_cached_catalog(
        &host,
        "http",
        "demo-cli",
    ));
    assert!(after.is_none());
}

#[test]
fn stale_endpoint_detection_covers_timeouts_52x_auth_and_incomplete_streams() {
    for err in [
        HostError::new("http_timeout", "request timed out after 20000ms"),
        HostError::new("acp_proxy_http", "ACP proxy returned HTTP 524: origin timeout"),
        HostError::new("acp_proxy_http", "ACP proxy returned HTTP 401: unauthorized"),
        HostError::new("acp_stream_incomplete", "ACP proxy stream closed before completion"),
        HostError::new("http", "SSE stream stalled after 90s without data"),
    ] {
        assert!(
            api::is_stale_endpoint_error(&err),
            "expected stale endpoint retry for {}: {}",
            err.code,
            err.message
        );
    }
    let user_err = HostError::new("acp_remote_turn", "Invalid model name");
    assert!(!api::is_stale_endpoint_error(&user_err));

    let host = FakeHost::default();
    let ctx = crate::stream::SseContext {
        session_id: "s-inc",
        turn_id: 1,
        emit_deltas: false,
    };
    let res = block_on(crate::stream::parse_and_emit_sse(
        &host,
        &ctx,
        ": keepalive\n\n",
    ));
    let err = res.err().expect("incomplete stream must error");
    assert_eq!(err.code, "acp_stream_incomplete");
}

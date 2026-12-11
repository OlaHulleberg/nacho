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
use nacho_contracts::storage::{KvDeleteReq, KvGetReq, KvGetRes, KvPutReq};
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
            other => Err(HostError::new("unknown_method", other)),
        }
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
            ("service.acp_host.custom", "ensure_endpoint") => encode(&AcpHostEndpoint {
                host_id: "custom".to_owned(),
                endpoint_url: "https://custom.example.com".to_owned(),
                headers: BTreeMap::from([("authorization".to_owned(), "Bearer custom".to_owned())]),
                ephemeral: true,
            }),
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

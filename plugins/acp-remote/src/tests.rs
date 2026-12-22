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
use crate::host::{Host, HostError, HostFuture, encode};
use crate::manifest::{MCP_TOKENS_NAMESPACE, PROVIDER_ID};

fn block_on<F: Future>(future: F) -> F::Output {
    let mut future = std::pin::pin!(future);
    nacho_sdk::poll_once(future.as_mut())
        .or_else(|_| nacho_sdk::poll_once(future))
        .expect("concurrent test futures should resolve on the second poll")
}

#[derive(Default)]
struct FakeHost {
    remote_calls: Mutex<Vec<String>>,
    pool_inputs: Mutex<Vec<Value>>,
    pool_raw_response: Mutex<Option<Value>>,
    pool_projection: Mutex<Value>,
    pool_error: Mutex<Option<HostError>>,
    kv: Mutex<BTreeMap<(String, String), Value>>,
    emitted: Mutex<Vec<String>>,
    preset: Mutex<Option<nacho_contracts::providers::ProviderPreset>>,
    registered_presets: Mutex<BTreeMap<String, nacho_contracts::providers::ProviderPreset>>,
    provider_calls: Mutex<Vec<String>>,
    warm_endpoint: Mutex<Option<AcpHostEndpoint>>,
    last_proxy_req: Mutex<Option<AcpProxyTurnReq>>,
    last_headers: Mutex<BTreeMap<String, String>>,
    last_extractor: Mutex<Option<SseDeltaExtractor>>,
    mcp_token_seen_in_kv: Mutex<bool>,
    ensure_refresh_flags: Mutex<Vec<bool>>,
    ensure_session_ids: Mutex<Vec<String>>,
    ensure_endpoint_error: Mutex<Option<HostError>>,
    fail_stale_proxy_once: Mutex<bool>,
    stream_calls: Mutex<usize>,
    stream_error: Mutex<Option<HostError>>,
    stream_queue: Mutex<Vec<Result<HttpResponse, HostError>>>,
    recover_terminal: Mutex<bool>,
    operation_responses: Mutex<Vec<Result<HttpResponse, HostError>>>,
    http_requests: Mutex<Vec<(String, Option<Value>)>>,
    models_response: Mutex<Option<HttpResponse>>,
    models_batch_response: Mutex<Option<HttpResponse>>,
    usage_batch_response: Mutex<Option<HttpResponse>>,
    auth_response: Mutex<Option<HttpResponse>>,
    stream_response: Mutex<Option<HttpResponse>>,
    versions_response: Mutex<Option<HttpResponse>>,
    update_response: Mutex<Option<HttpResponse>>,
    update_side_effect: Mutex<Option<nacho_contracts::acp_remote::AcpHarnessVersionStatus>>,
    update_calls: Mutex<Vec<String>>,
    update_phases_seen: Mutex<Vec<BTreeMap<String, nacho_contracts::acp_remote::AcpUpdatePhase>>>,
    upstream_response: Mutex<Option<HttpResponse>>,
    scheduled_timers: Mutex<Vec<String>>,
    scheduled_timer_reqs: Mutex<Vec<nacho_contracts::timer::ScheduleTimerReq>>,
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
            "kv_compare_put" => {
                let req: nacho_contracts::storage::KvComparePutReq = serde_json::from_value(input).unwrap();
                let key = (req.write.namespace, req.write.key);
                let mut kv = self.kv.lock().unwrap();
                if kv.get(&key) != req.expected.as_ref() {
                    return Ok(Value::Bool(false));
                }
                kv.insert(key, req.write.value);
                Ok(Value::Bool(true))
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

    fn operation_response(req: nacho_contracts::http::HttpRequest) -> Result<Value, HostError> {
        assert_eq!(req.method, "GET");
        let id = req.url.rsplit('/').next().unwrap();
        assert_eq!(id.len(), 64);
        encode(&HttpResponse {
            status: 200,
            headers: BTreeMap::new(),
            body: serde_json::json!({
                "operation_id":id, "phase":"terminal",
                "receipt":{"type":"done","answer":"recovered"}
            }).to_string(),
        })
    }

    fn warm_grant(&self, input: Value) -> Result<Value, HostError> {
        self.remote_calls.lock().unwrap().push("acp_grant".into());
        if input["ephemeral"] != true {
            if input["harness_id"].is_null() {
                return Ok(serde_json::json!({
                    "endpoint":{"host_id":"custom","endpoint_url":"https://session.example.com",
                        "headers":{"authorization":"Bearer proxy-secret"},"ephemeral":true},
                    "ticket":"steer-ticket","revision":1,"idle_timeout_secs":60,
                    "expires_at_ms":crate::updates::now_epoch_ms()+30_000
                }));
            }
            assert_eq!(input["harness_id"], "demo-cli");
            assert_eq!(input["session_id"], "sess-42");
            return Ok(serde_json::json!({
                "deployment_id":"pool-fixture",
                "endpoint":{"host_id":"custom","endpoint_url":"https://acp.example.com",
                    "headers":{"authorization":"Bearer proxy-secret"},"ephemeral":true},
                "ticket":"grant-ticket", "revision":1, "idle_timeout_secs":60,
                "mcp_public_base_url":"https://worker.example.com",
                "expires_at_ms":crate::updates::now_epoch_ms()+30_000, "harness":sample_harness()
            }));
        }
        assert_eq!(input["harness_id"], "demo-cli");
        assert!(input.get("session_id").is_none());
        Ok(serde_json::json!({
            "endpoint":{"host_id":"remote","endpoint_url":sample_http_config().static_http.endpoint_url},
            "ticket":"temporary", "revision":1, "idle_timeout_secs":60,
            "expires_at_ms":crate::updates::now_epoch_ms()+30_000, "harness":sample_harness()
        }))
    }

    fn pool_operation(&self, input: Value) -> Result<Value, HostError> {
        self.pool_inputs.lock().unwrap().push(input.clone());
        let snapshot = self.pool_projection.lock().unwrap().clone();
        if input["method"] == "list" {
            assert_eq!(input["input"]["include_catalogs"], true);
            self.pool_error.lock().unwrap().clone().map_or(Ok(snapshot), Err)
        } else if input["include_acp_projection"] == false {
            Ok(self
                .pool_raw_response
                .lock()
                .unwrap()
                .clone()
                .unwrap_or_else(|| serde_json::json!({"ok":true})))
        } else {
            assert_eq!(input["include_acp_projection"], true);
            Ok(serde_json::json!({"result":{"ok":true},"acp_projection":snapshot}))
        }
    }

    fn handle_register_provider(&self, input: Value) -> Result<Value, HostError> {
        let preset: nacho_contracts::providers::ProviderPreset =
            serde_json::from_value(input["preset"].clone()).unwrap();
        let id = preset.id.clone();
        self.provider_calls
            .lock()
            .unwrap()
            .push(format!("register:{id}"));
        *self.preset.lock().unwrap() = Some(preset.clone());
        self.registered_presets.lock().unwrap().insert(id, preset);
        Ok(Value::Null)
    }

    fn handle_unregister_provider(&self, input: Value) -> Result<Value, HostError> {
        let id = input["id"].as_str().unwrap_or_default().to_owned();
        self.provider_calls
            .lock()
            .unwrap()
            .push(format!("unregister:{id}"));
        self.registered_presets.lock().unwrap().remove(&id);
        let mut last = self.preset.lock().unwrap();
        if last.as_ref().is_some_and(|preset| preset.id == id) {
            *last = None;
        }
        Ok(Value::Null)
    }

    fn handle_timer_schedule(&self, input: Value) -> Result<Value, HostError> {
        if let Some(topic) = input.get("topic").and_then(Value::as_str) {
            self.scheduled_timers.lock().unwrap().push(topic.to_owned());
        }
        if let Ok(req) = serde_json::from_value::<nacho_contracts::timer::ScheduleTimerReq>(input) {
            self.scheduled_timer_reqs.lock().unwrap().push(req);
        }
        Ok(Value::Null)
    }

    fn handle_complete(&self, req: nacho_contracts::http::HttpRequest) -> Result<Value, HostError> {
        let body: Value = serde_json::from_str(req.body.as_deref().unwrap()).unwrap();
        assert_eq!(req.method, "POST");
        assert!(body.get("operation_id").is_none());
        assert!(body.get("tools").is_none());
        *self.last_proxy_req.lock().unwrap() = Some(serde_json::from_value(body).unwrap());
        encode(&HttpResponse {
            status: 200,
            headers: BTreeMap::new(),
            body: r#"{"content":"clean answer","finish_reason":"stop"}"#.into(),
        })
    }

    fn record_http_request(&self, req: &nacho_contracts::http::HttpRequest) {
        let parsed = req
            .body
            .as_deref()
            .and_then(|b| serde_json::from_str::<Value>(b).ok());
        self.http_requests
            .lock()
            .unwrap()
            .push((req.url.clone(), parsed));
    }

    fn match_canned_http(&self, url: &str) -> Option<Result<Value, HostError>> {
        let slot = if url.ends_with("/v1/models/batch") {
            &self.models_batch_response
        } else if url.ends_with("/v1/usage/limits/batch") {
            &self.usage_batch_response
        } else if url.ends_with("/v1/versions/check") {
            &self.versions_response
        } else if url.contains("upstream.example.com") {
            &self.upstream_response
        } else if url.contains("/v1/auth/") {
            &self.auth_response
        } else {
            return None;
        };
        slot.lock().unwrap().clone().map(|resp| encode(&resp))
    }

    fn queued_operation_response(&self, url: &str) -> Option<Result<Value, HostError>> {
        if !url.contains("/v1/operations/") {
            return None;
        }
        let mut queued = self.operation_responses.lock().unwrap();
        if queued.is_empty() {
            return None;
        }
        let op_id = url.rsplit('/').next().unwrap_or_default();
        Some(match queued.remove(0) {
            Ok(mut resp) => {
                resp.body = resp.body.replace("{{operation_id}}", op_id);
                encode(&resp)
            }
            Err(err) => Err(err),
        })
    }

    fn steer_response(req: &nacho_contracts::http::HttpRequest) -> Result<Value, HostError> {
        assert_eq!(req.method, "POST");
        assert_eq!(req.headers["authorization"], "Bearer proxy-secret");
        encode(&HttpResponse {
            status: 200,
            headers: BTreeMap::new(),
            body: r#"{"accepted":true}"#.into(),
        })
    }

    fn handle_http_request(&self, input: Value) -> Result<Value, HostError> {
        let req: nacho_contracts::http::HttpRequest = serde_json::from_value(input).unwrap();
        self.record_http_request(&req);
        if let Some(res) = self.queued_operation_response(&req.url) {
            return res;
        }
        if *self.recover_terminal.lock().unwrap() && req.url.contains("/v1/operations/") {
            return Self::operation_response(req);
        }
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
        if req.url.ends_with("/steer") {
            return Self::steer_response(&req);
        }
        if req.url.ends_with("/v1/complete") {
            return self.handle_complete(req);
        }
        if let Some(res) = self.match_canned_http(&req.url) {
            return res;
        }
        if req.url.ends_with("/v1/models") {
            let resp = self
                .models_response
                .lock()
                .unwrap()
                .clone()
                .unwrap_or_else(|| HttpResponse {
                    status: 200,
                    headers: BTreeMap::new(),
                    body: serde_json::json!({ "models": [] }).to_string(),
                });
            return encode(&resp);
        }
        if req.url.ends_with("/v1/update") {
            return self.handle_update_request(req.body.as_deref());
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

    fn handle_update_request(&self, body: Option<&str>) -> Result<Value, HostError> {
        let harness_id = body
            .and_then(|b| serde_json::from_str::<Value>(b).ok())
            .and_then(|v| {
                v.pointer("/harness/id")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_default();
        self.update_calls.lock().unwrap().push(harness_id.clone());
        let phases = self
            .kv
            .lock()
            .unwrap()
            .get(&(
                crate::manifest::NAMESPACE.to_owned(),
                "version_statuses".to_owned(),
            ))
            .and_then(|v| {
                serde_json::from_value::<
                    BTreeMap<String, nacho_contracts::acp_remote::AcpHarnessVersionStatus>,
                >(v.clone())
                .ok()
            })
            .map(|m| {
                m.into_values()
                    .map(|st| (st.harness_id, st.phase))
                    .collect()
            })
            .unwrap_or_default();
        self.update_phases_seen.lock().unwrap().push(phases);
        self.apply_update_side_effect();
        if let Some(resp) = self.update_response.lock().unwrap().clone() {
            return encode(&resp);
        }
        encode(&HttpResponse {
            status: 200,
            headers: BTreeMap::new(),
            body: serde_json::to_string(&nacho_contracts::acp_remote::AcpProxyUpdateRes {
                harness_id,
                installed: true,
                installed_version: Some("2.0.0".to_owned()),
                detail: Some("2.0.0".to_owned()),
                output: Some("upgraded".to_owned()),
            })
            .unwrap(),
        })
    }

    fn apply_update_side_effect(&self) {
        let Some(status) = self.update_side_effect.lock().unwrap().take() else {
            return;
        };
        let mut map = self
            .kv
            .lock()
            .unwrap()
            .get(&(
                crate::manifest::NAMESPACE.to_owned(),
                "version_statuses".to_owned(),
            ))
            .cloned()
            .and_then(|value| {
                serde_json::from_value::<
                    BTreeMap<String, nacho_contracts::acp_remote::AcpHarnessVersionStatus>,
                >(value)
                .ok()
            })
            .unwrap_or_default();
        map.insert(format!("{}:{}", status.host_id, status.harness_id), status);
        self.kv.lock().unwrap().insert(
            (
                crate::manifest::NAMESPACE.to_owned(),
                "version_statuses".to_owned(),
            ),
            serde_json::to_value(&map).unwrap(),
        );
    }

    fn handle_stream(&self, input: Value) -> Result<Value, HostError> {
        *self.stream_calls.lock().unwrap() += 1;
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
        {
            let mut queue = self.stream_queue.lock().unwrap();
            if !queue.is_empty() {
                return match queue.remove(0) {
                    Ok(resp) => encode(&resp),
                    Err(err) => Err(err),
                };
            }
        }
        if let Some(err) = self.stream_error.lock().unwrap().clone() {
            return Err(err);
        }
        if let Some(resp) = self.stream_response.lock().unwrap().clone() {
            return encode(&resp);
        }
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
        if service == services::HTTP || method == "pool_operation" {
            self.remote_calls.lock().unwrap().push(method.to_owned());
        }
        let out = match (service, method) {
            (services::RUNTIMES, "pool_operation") => self.pool_operation(input),
            (services::RUNTIMES, "acp_grant") => self.warm_grant(input),
            (services::RUNTIMES, "acp_release") => {
                self.remote_calls.lock().unwrap().push(method.into());
                Ok(Value::Null)
            }
            (services::STORAGE, _) => self.handle_storage(method, input),
            (services::HTTP, "request_stream") => self.handle_stream(input),
            (services::HTTP, "request") => self.handle_http_request(input),
            (services::TIMER, "schedule") => self.handle_timer_schedule(input),
            ("service.acp_host.custom", "peek_endpoint") => {
                encode(&*self.warm_endpoint.lock().unwrap())
            }
            (services::PROVIDERS, "register_provider") => self.handle_register_provider(input),
            (services::PROVIDERS, "unregister_provider") => {
                self.handle_unregister_provider(input)
            }
            ("service.acp_host.custom", "ensure_endpoint") => {
                let force = input["force_refresh"] == true;
                let sid = input["session_id"].as_str().unwrap_or_default().to_owned();
                self.ensure_refresh_flags.lock().unwrap().push(force);
                self.ensure_session_ids.lock().unwrap().push(sid);
                if let Some(err) = self.ensure_endpoint_error.lock().unwrap().clone() {
                    Err(err)
                } else {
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
            reasoning_effort_value: None,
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
        update: None,
        models: Vec::new(),
        fast_models: vec![nacho_contracts::providers::FastModelCandidate {
            model: "quick".into(),
            priority: 600,
        }],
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
        audio: Vec::new(),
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
            reasoning_effort_value: None,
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
            supports_audio: false,
            id: id.to_owned(),
            label: label.to_owned(),
            reasoning_levels: Vec::new(),
            reasoning_options: Vec::new(),
        }],
        ..AcpDiscoveredCatalog::default()
    }
}

#[test]
fn per_harness_model_cache_isolates_writes() {
    let host = setup_configured_host();
    block_on(crate::models::save_cached_catalog(
        &host,
        "http",
        "claude",
        &single_model_catalog("claude-old", "Claude Old"),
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
            supports_audio: false,
            id: "stale-old-model".to_owned(),
            label: "Stale".to_owned(),
            reasoning_levels: Vec::new(),
            reasoning_options: Vec::new(),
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

fn updatable_harness(id: &str, label: &str) -> AcpHarnessProfile {
    use nacho_contracts::acp_remote::{AcpHarnessUpdateSpec, AcpLatestVersionSource};

    let mut h = sample_harness();
    h.id = id.to_owned();
    h.label = label.to_owned();
    h.command = id.to_owned();
    h.update = Some(AcpHarnessUpdateSpec {
        min_major_version: None,
        version_args: vec!["--version".to_owned()],
        latest_source: Some(AcpLatestVersionSource::JsonHttp {
            url: "https://upstream.example.com/latest".to_owned(),
            pointer: "/version".to_owned(),
        }),
        update_command: Some(format!("upgrade-{id}")),
    });
    h
}

#[test]
fn semver_comparison_handles_stable_and_prerelease() {
    assert!(crate::semver::is_newer("1.0.0", "1.0.1"));
    assert!(crate::semver::is_newer("0.118.0", "0.119.0"));
    assert!(crate::semver::is_newer("1.0.0-beta.1", "1.0.0"));
    assert!(crate::semver::is_newer("1.0.0-alpha.2", "1.0.0-alpha.10"));
    assert!(!crate::semver::is_newer("1.2.3", "1.2.3"));
    assert!(!crate::semver::is_newer("2.0.0", "1.9.9"));
    assert_eq!(
        crate::semver::extract_semver("v2.1.104 (CLI)"),
        Some("2.1.104".to_owned())
    );
}

fn setup_updatable_host() -> FakeHost {
    let host = setup_configured_host();
    let _ = block_on(api::dispatch(
        &host,
        services::ACP_REMOTE,
        "register_harness",
        encode(&RegisterAcpHarnessReq {
            harness: updatable_harness("demo-cli", "Demo CLI"),
        })
        .unwrap(),
    ))
    .unwrap();
    host
}

fn render_slot(host: &FakeHost, slot: &str) -> Value {
    block_on(api::dispatch(
        host,
        crate::manifest::UI_SERVICE,
        "render_ui",
        serde_json::json!({ "slot": slot }),
    ))
    .unwrap()
}

fn set_json_resp(slot: &Mutex<Option<HttpResponse>>, body: String) {
    *slot.lock().unwrap() = Some(HttpResponse {
        status: 200,
        headers: BTreeMap::new(),
        body,
    });
}

#[test]
fn check_versions_never_renders_sidebar_strip_and_dismisses() {
    use nacho_contracts::acp_remote::{
        AcpHarnessVersionStatus, AcpProxyInstalledVersion, AcpProxyVersionsCheckRes,
    };

    let host = setup_updatable_host();
    assert!(render_slot(&host, "sidebar_footer").is_null());

    set_json_resp(
        &host.upstream_response,
        serde_json::json!({ "version": "2.0.0" }).to_string(),
    );
    set_json_resp(
        &host.versions_response,
        serde_json::to_string(&AcpProxyVersionsCheckRes {
            versions: vec![AcpProxyInstalledVersion {
                harness_id: "demo-cli".to_owned(),
                installed: true,
                version: Some("1.5.0".to_owned()),
                detail: None,
            }],
        })
        .unwrap(),
    );
    let checked: Vec<AcpHarnessVersionStatus> = serde_json::from_value(
        block_on(api::dispatch(
            &host,
            services::ACP_REMOTE,
            "check_versions",
            serde_json::json!({ "force": true }),
        ))
        .unwrap(),
    )
    .unwrap();
    assert!(checked.len() == 1 && checked[0].update_available);

    assert!(render_slot(&host, "sidebar_footer").is_null());
    assert!(render_slot(&host, "sidebar_footer_compact").is_null());

    let _ = block_on(api::dispatch(
        &host,
        services::ACP_REMOTE,
        "dismiss_update",
        serde_json::json!({ "harness_id": "demo-cli", "latest_version": "2.0.0" }),
    ))
    .unwrap();
    assert!(render_slot(&host, "sidebar_footer").is_null());
}

#[test]
fn update_harness_refreshes_models_and_schedules_clear_timer() {
    use nacho_contracts::acp_remote::{
        AcpDiscoveredCatalog, AcpDiscoveredModel, AcpHarnessAuthReq, AcpHarnessVersionStatus,
        AcpProxyUpdateRes, AcpUpdatePhase,
    };

    let host = setup_updatable_host();
    set_json_resp(&host.upstream_response, r#"{"version":"2.0.0"}"#.to_owned());
    set_json_resp(
        &host.update_response,
        serde_json::to_string(&AcpProxyUpdateRes {
            harness_id: "demo-cli".to_owned(),
            installed: true,
            installed_version: Some("2.0.0".to_owned()),
            detail: Some("2.0.0".to_owned()),
            output: Some("upgraded".to_owned()),
        })
        .unwrap(),
    );
    set_json_resp(
        &host.models_response,
        serde_json::to_string(&AcpDiscoveredCatalog {
            models: vec![AcpDiscoveredModel {
                supports_audio: false,
                id: "model-v2".to_owned(),
                label: "Model V2".to_owned(),
                reasoning_levels: Vec::new(),
                reasoning_options: Vec::new(),
            }],
            ..AcpDiscoveredCatalog::default()
        })
        .unwrap(),
    );
    let req = encode(&AcpHarnessAuthReq {
        harness_id: "demo-cli".to_owned(),
    })
    .unwrap();
    let updated: AcpHarnessVersionStatus = serde_json::from_value(
        block_on(api::dispatch(&host, services::ACP_REMOTE, "update_harness", req)).unwrap(),
    )
    .unwrap();
    assert_eq!(updated.phase, AcpUpdatePhase::Succeeded);
    assert!(!updated.update_available);
    assert_eq!(updated.installed_version.as_deref(), Some("2.0.0"));

    let cat = block_on(crate::models::load_cached_catalog(&host, "http", "demo-cli")).unwrap();
    assert_eq!(cat.models[0].id, "model-v2");
    assert!(
        host.scheduled_timers
            .lock()
            .unwrap()
            .iter()
            .any(|t| t == crate::manifest::CLEAR_UPDATE_NOTICE_TOPIC)
    );
    block_on(api::handle_event(
        &host,
        crate::manifest::CLEAR_UPDATE_NOTICE_TOPIC,
        Value::Null,
    ))
    .unwrap();
    assert!(render_slot(&host, "sidebar_footer").is_null());
}

#[test]
fn passive_startup_check_does_not_wake_sleeping_on_demand_host() {
    use nacho_contracts::acp_remote::{
        AcpHostDescriptor, AcpHostKind, AcpHostReadiness, RegisterAcpHostReq,
    };

    let host = FakeHost::default();
    let _ = block_on(api::dispatch(
        &host,
        services::ACP_REMOTE,
        "register_harness",
        encode(&RegisterAcpHarnessReq {
            harness: updatable_harness("demo-cli", "Demo CLI"),
        })
        .unwrap(),
    ))
    .unwrap();
    let _ = block_on(api::dispatch(
        &host,
        services::ACP_REMOTE,
        "register_host",
        encode(&RegisterAcpHostReq {
            host: AcpHostDescriptor {
                id: "custom".to_owned(),
                plugin_id: "plugin.custom".to_owned(),
                service: "service.acp_host.custom".to_owned(),
                label: "Custom On-Demand".to_owned(),
                icon: "cloud".to_owned(),
                description: "On-demand VM".to_owned(),
                connection_id: None,
                kind: AcpHostKind::OnDemand,
                priority: 90,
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
    *host.upstream_response.lock().unwrap() = Some(HttpResponse {
        status: 200,
        headers: BTreeMap::new(),
        body: serde_json::json!({ "version": "3.0.0" }).to_string(),
    });
    block_on(api::handle_event(
        &host,
        crate::manifest::AUTO_VERSION_CHECK_TOPIC,
        Value::Null,
    ))
    .unwrap();
    assert!(host.ensure_refresh_flags.lock().unwrap().is_empty());
}

fn setup_ephemeral_host() -> FakeHost {
    use nacho_contracts::acp_remote::{
        AcpHostDescriptor, AcpHostKind, AcpHostReadiness, RegisterAcpHostReq,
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
    host.emitted.lock().unwrap().clear();
    host
}

fn mcp_token_count(host: &FakeHost) -> usize {
    host.kv
        .lock()
        .unwrap()
        .keys()
        .filter(|(ns, _)| ns == MCP_TOKENS_NAMESPACE)
        .count()
}

#[test]
fn stream_drop_after_tool_side_effect_errors_without_replaying_post() {
    let host = setup_ephemeral_host();
    let sse = concat!(
        "data: {\"type\":\"tool_call\",\"tool\":\"run_command\",\"arguments\":{\"cmd\":\"echo hi\"}}\n\n",
        "data: {\"type\":\"tool_result\",\"tool\":\"run_command\",\"output\":\"hi\"}\n\n",
    );
    set_json_resp(&host.stream_response, sse.to_owned());

    let res = block_on(api::dispatch(
        &host,
        services::ACP_REMOTE,
        "run_external_turn",
        encode(&sample_turn()).unwrap(),
    ));
    let err = res.expect_err("stream drop after tool must error");
    assert_eq!(err.code, "acp_stream_incomplete");
    assert_eq!(*host.stream_calls.lock().unwrap(), 1);
    assert_eq!(*host.ensure_refresh_flags.lock().unwrap(), vec![false]);
    assert!(*host.mcp_token_seen_in_kv.lock().unwrap());
    assert_eq!(mcp_token_count(&host), 0);
    let emitted = host.emitted.lock().unwrap();
    assert!(emitted.iter().any(|t| t == topics::AGENT_TOOL_CALL));
    assert!(emitted.iter().any(|t| t == topics::AGENT_TOOL_RESULT));
}

#[test]
fn stream_drop_after_first_text_delta_without_done_errors_without_replaying_post() {
    let host = setup_ephemeral_host();
    let sse = concat!(
        "data: {\"type\":\"tool_call\",\"tool\":\"write_file\",\"arguments\":{\"path\":\"a.txt\"}}\n\n",
        "data: {\"type\":\"delta\",\"text\":\"Partial text before disconnect\"}\n\n",
    );
    set_json_resp(&host.stream_response, sse.to_owned());

    let res = block_on(api::dispatch(
        &host,
        services::ACP_REMOTE,
        "run_external_turn",
        encode(&sample_turn()).unwrap(),
    ));
    let err = res.expect_err("partial text without done must error");
    assert_eq!(err.code, "acp_stream_incomplete");
    assert_eq!(*host.stream_calls.lock().unwrap(), 1);
    assert_eq!(*host.ensure_refresh_flags.lock().unwrap(), vec![false]);
    assert_eq!(mcp_token_count(&host), 0);

    let parse_host = FakeHost::default();
    let ctx = crate::stream::SseContext {
        session_id: "s-inc",
        turn_id: 1,
        host_id: "custom",
        harness_id: "demo-cli",
        harness_label: "Demo CLI",
        model: "demo-model",
    };
    let partial_err = block_on(crate::stream::parse_and_emit_sse(&parse_host, &ctx, sse))
        .err()
        .expect("partial SSE stream must error without done");
    assert_eq!(partial_err.code, "acp_stream_incomplete");
    let emitted = parse_host.emitted.lock().unwrap();
    assert!(emitted.iter().any(|t| t == topics::AGENT_TOOL_CALL));
    assert!(!emitted.iter().any(|t| t == topics::AGENT_DELTA));

    let keepalive_err = block_on(crate::stream::parse_and_emit_sse(
        &parse_host,
        &ctx,
        ": keepalive\n\n",
    ))
    .err()
    .expect("keepalive-only stream must error");
    assert_eq!(keepalive_err.code, "acp_stream_incomplete");
}

#[test]
fn mid_stream_stall_does_not_replay_while_pre_first_byte_5xx_retries_once() {
    let timeout_host = setup_ephemeral_host();
    *timeout_host.stream_error.lock().unwrap() = Some(HostError::new(
        "http_timeout",
        "stream stalled after 90s without data",
    ));
    let timeout_err = block_on(api::dispatch(
        &timeout_host,
        services::ACP_REMOTE,
        "run_external_turn",
        encode(&sample_turn()).unwrap(),
    ))
    .expect_err("timeout must fail");
    assert_eq!(timeout_err.code, "http_timeout");
    assert_eq!(*timeout_host.stream_calls.lock().unwrap(), 1);
    assert_eq!(*timeout_host.ensure_refresh_flags.lock().unwrap(), vec![false]);
    assert_eq!(mcp_token_count(&timeout_host), 0);

    let http_host = setup_ephemeral_host();
    *http_host.stream_response.lock().unwrap() = Some(HttpResponse {
        status: 503,
        headers: BTreeMap::new(),
        body: "upstream unavailable".to_owned(),
    });
    let http_err = block_on(api::dispatch(
        &http_host,
        services::ACP_REMOTE,
        "run_external_turn",
        encode(&sample_turn()).unwrap(),
    ))
    .expect_err("persistent HTTP 503 must fail after one refresh retry");
    assert_eq!(http_err.code, "acp_proxy_http");
    assert_eq!(*http_host.stream_calls.lock().unwrap(), 2);
    assert_eq!(
        *http_host.ensure_refresh_flags.lock().unwrap(),
        vec![false, true]
    );
    assert_eq!(mcp_token_count(&http_host), 0);
}

#[test]
fn mid_stream_body_read_error_does_not_replay_post() {
    let body_host = setup_ephemeral_host();
    *body_host.stream_error.lock().unwrap() = Some(HostError::new(
        "http",
        "error reading a body from connection: unexpected EOF",
    ));
    let body_err = block_on(api::dispatch(
        &body_host,
        services::ACP_REMOTE,
        "run_external_turn",
        encode(&sample_turn()).unwrap(),
    ))
    .expect_err("mid-stream body error must fail without replay");
    assert_eq!(body_err.code, "http");
    assert_eq!(*body_host.stream_calls.lock().unwrap(), 1);
    assert_eq!(*body_host.ensure_refresh_flags.lock().unwrap(), vec![false]);
    assert_eq!(mcp_token_count(&body_host), 0);
}

#[test]
fn failed_endpoint_acquisition_does_not_mint_or_leak_mcp_token() {
    let host = setup_ephemeral_host();
    *host.ensure_endpoint_error.lock().unwrap() =
        Some(HostError::new("acp_host_unavailable", "endpoint wake failed"));

    let err = block_on(api::dispatch(
        &host,
        services::ACP_REMOTE,
        "run_external_turn",
        encode(&sample_turn()).unwrap(),
    ))
    .expect_err("endpoint failure must error");
    assert_eq!(err.code, "acp_host_unavailable");
    assert_eq!(*host.stream_calls.lock().unwrap(), 0);
    assert_eq!(mcp_token_count(&host), 0);
}

#[test]
fn clean_sse_stream_with_done_without_answer_field_returns_accumulated_deltas() {
    let host = setup_ephemeral_host();
    let sse = concat!(
        "data: {\"type\":\"delta\",\"text\":\"Hello \"}\n\n",
        "data: {\"type\":\"delta\",\"text\":\"complete\"}\n\n",
        "data: {\"type\":\"done\",\"external_session_id\":\"ext-clean\"}\n\n",
    );
    set_json_resp(&host.stream_response, sse.to_owned());

    let res: ExternalTurnRes = serde_json::from_value(
        block_on(api::dispatch(
            &host,
            services::ACP_REMOTE,
            "run_external_turn",
            encode(&sample_turn()).unwrap(),
        ))
        .unwrap(),
    )
    .unwrap();
    assert_eq!(res.answer, "Hello complete");
    assert_eq!(*host.stream_calls.lock().unwrap(), 1);
    assert_eq!(mcp_token_count(&host), 0);
}

#[test]
fn looks_like_auth_error_detects_generic_phrases_and_bounds_answer_length() {
    for sample in [
        "Failed to authenticate: OAuth session expired and could not be refreshed",
        "OAuth token has expired",
        "Authentication failed for user",
        "You are Not Logged In",
        "Session expired, please retry",
        "Please run /login to continue",
        "oauth error: invalid_grant",
        "HTTP 401 Unauthorized",
        "Refresh token expired",
    ] {
        assert!(crate::auth::looks_like_auth_error(sample), "missed: {sample}");
    }
    assert!(!crate::auth::looks_like_auth_error("Build passed with 0 warnings"));

    for answer in [
        "Failed to authenticate: OAuth session expired and could not be refreshed",
        "OAuth session expired",
        "OAuth token has expired. Please sign in again.",
        "Authentication failed for user",
        "Please run /login to continue",
        "Not logged in · run /login",
        "  Not logged in",
    ] {
        assert!(
            crate::auth::looks_like_turn_answer_auth_error(answer),
            "missed CLI auth answer: {answer}"
        );
    }

    for benign in [
        "HTTP 401 Unauthorized means the access token expired — check your refresh middleware.",
        "HTTP 401 Unauthorized",
        "Refresh token expired",
        "Session expired, please retry",
        "oauth error: invalid_grant",
        "The user is not logged in because the session cookie is missing.",
        "Build passed with 0 warnings",
    ] {
        assert!(
            !crate::auth::looks_like_turn_answer_auth_error(benign),
            "false positive on benign answer: {benign}"
        );
    }

    let long_doc = format!(
        "{} failed to authenticate {}",
        "explanation ".repeat(60),
        "details"
    );
    assert!(!crate::auth::looks_like_turn_answer_auth_error(&long_doc));
}

fn seed_signed_in_updatable_host() -> FakeHost {
    use nacho_contracts::acp_remote::{AcpAuthState, AcpAuthStatus};

    let host = setup_updatable_host();
    let mut harness = updatable_harness("demo-cli", "Demo CLI");
    harness.auth = Some(nacho_contracts::acp_remote::AcpHarnessAuthSpec::default());
    let _ = block_on(api::dispatch(
        &host,
        services::ACP_REMOTE,
        "register_harness",
        encode(&RegisterAcpHarnessReq { harness }).unwrap(),
    ))
    .unwrap();
    let status = AcpAuthStatus {
        harness_id: "demo-cli".to_owned(),
        host_id: "http".to_owned(),
        state: AcpAuthState::SignedIn,
        identity: Some("user@example.com".to_owned()),
        detail: Some("Signed in".to_owned()),
        checked_at_ms: Some(crate::updates::now_epoch_ms()),
    };
    block_on(crate::auth::save_cached_status(&host, &status)).unwrap();
    host.emitted.lock().unwrap().clear();
    host.scheduled_timers.lock().unwrap().clear();
    host
}

fn sample_turn_req(session_id: &str) -> ExternalTurnReq {
    ExternalTurnReq {
        session_id: session_id.to_owned(),
        turn_id: 1,
        prompt: "yo".to_owned(),
        audio: Vec::new(),
        images: Vec::new(),
        system_prompt: None,
        fresh: true,
        model_config: ModelConfig {
            provider: "acp:demo-cli".to_owned(),
            model: "demo-cli".to_owned(),
            api_key: None,
            base_url: None,
            account_id: None,
            max_tokens: None,
            reasoning_effort: None,
            reasoning_effort_value: None,
            permission_mode: None,
        },
    }
}

#[test]
fn failed_turn_auth_error_invalidates_auth_and_piggybacks_version_check() {
    use nacho_contracts::acp_remote::{AcpAuthState, ListAcpRemoteRes};

    let host = seed_signed_in_updatable_host();
    let sse = "data: {\"type\":\"error\",\"message\":\"Failed to authenticate: OAuth session expired and could not be refreshed\"}\n\n";
    set_json_resp(&host.stream_response, sse.to_owned());

    let res = block_on(api::dispatch(
        &host,
        services::ACP_REMOTE,
        "run_external_turn",
        encode(&sample_turn_req("s-auth-err")).unwrap(),
    ));
    assert!(res.is_err());

    let snap: ListAcpRemoteRes = serde_json::from_value(
        block_on(api::dispatch(&host, services::ACP_REMOTE, "list", Value::Null)).unwrap(),
    )
    .unwrap();
    let st = snap
        .auth_statuses
        .iter()
        .find(|s| s.harness_id == "demo-cli")
        .unwrap();
    assert_eq!(st.state, AcpAuthState::SignedOut);
    assert_eq!(st.detail.as_deref(), Some("Session expired — sign in again"));
    assert!(st.checked_at_ms.is_some());
    assert!(host.emitted.lock().unwrap().iter().any(|t| t == topics::UI_UPDATED));
    assert!(
        host.scheduled_timers
            .lock()
            .unwrap()
            .iter()
            .any(|t| t == crate::manifest::AUTO_VERSION_CHECK_TOPIC)
    );
}

#[test]
fn turn_text_answer_auth_error_invalidates_auth_immediately() {
    use nacho_contracts::acp_remote::{AcpAuthState, ListAcpRemoteRes};

    let host = seed_signed_in_updatable_host();
    block_on(crate::models::save_cached_catalog(
        &host,
        "http",
        "demo-cli",
        &single_model_catalog("demo-model", "Demo Model"),
    ))
    .unwrap();
    let sse = "data: {\"type\":\"done\",\"answer\":\"Failed to authenticate: OAuth session expired and could not be refreshed\"}\n\n";
    set_json_resp(&host.stream_response, sse.to_owned());

    let res = block_on(api::dispatch(
        &host,
        services::ACP_REMOTE,
        "run_external_turn",
        encode(&sample_turn_req("s-auth-txt")).unwrap(),
    ));
    assert!(res.is_ok());

    let snap: ListAcpRemoteRes = serde_json::from_value(
        block_on(api::dispatch(&host, services::ACP_REMOTE, "list", Value::Null)).unwrap(),
    )
    .unwrap();
    let st = snap
        .auth_statuses
        .iter()
        .find(|s| s.harness_id == "demo-cli")
        .unwrap();
    assert_eq!(st.state, AcpAuthState::SignedOut);
    assert_eq!(st.detail.as_deref(), Some("Session expired — sign in again"));
    assert!(
        block_on(crate::models::load_cached_catalog(&host, "http", "demo-cli")).is_none()
    );
}

#[test]
fn normal_short_turn_answer_mentioning_auth_terms_preserves_auth_and_models() {
    use nacho_contracts::acp_remote::{AcpAuthState, ListAcpRemoteRes};

    let host = seed_signed_in_updatable_host();
    block_on(crate::models::save_cached_catalog(
        &host,
        "http",
        "demo-cli",
        &single_model_catalog("demo-model", "Demo Model"),
    ))
    .unwrap();
    let sse = "data: {\"type\":\"done\",\"answer\":\"HTTP 401 Unauthorized means the access token expired — check your refresh middleware.\"}\n\n";
    set_json_resp(&host.stream_response, sse.to_owned());

    let res = block_on(api::dispatch(
        &host,
        services::ACP_REMOTE,
        "run_external_turn",
        encode(&sample_turn_req("s-benign-auth")).unwrap(),
    ));
    assert!(res.is_ok());

    let snap: ListAcpRemoteRes = serde_json::from_value(
        block_on(api::dispatch(&host, services::ACP_REMOTE, "list", Value::Null)).unwrap(),
    )
    .unwrap();
    let st = snap
        .auth_statuses
        .iter()
        .find(|s| s.harness_id == "demo-cli")
        .unwrap();
    assert_eq!(st.state, AcpAuthState::SignedIn);
    assert_eq!(st.identity.as_deref(), Some("user@example.com"));
    assert_eq!(st.detail.as_deref(), Some("Signed in"));
    let cat = block_on(crate::models::load_cached_catalog(&host, "http", "demo-cli"))
        .expect("discovered models must remain cached");
    assert_eq!(cat.models.len(), 1);
    assert_eq!(cat.models[0].id, "demo-model");
}

fn configure_stale_sync_responses(host: &FakeHost) {
    use nacho_contracts::acp_remote::{
        AcpAuthState, AcpAuthStatus, AcpProxyInstalledVersion, AcpProxyVersionsCheckRes,
    };

    set_json_resp(
        &host.auth_response,
        serde_json::to_string(&AcpAuthStatus {
            harness_id: "demo-cli".to_owned(),
            host_id: "http".to_owned(),
            state: AcpAuthState::SignedOut,
            identity: None,
            detail: Some("Session expired".to_owned()),
            checked_at_ms: Some(crate::updates::now_epoch_ms()),
        })
        .unwrap(),
    );
    set_json_resp(&host.upstream_response, r#"{"version":"2.1.346"}"#.to_owned());
    set_json_resp(
        &host.versions_response,
        serde_json::to_string(&AcpProxyVersionsCheckRes {
            versions: vec![AcpProxyInstalledVersion {
                harness_id: "demo-cli".to_owned(),
                installed: true,
                version: Some("2.1.341".to_owned()),
                detail: None,
            }],
        })
        .unwrap(),
    );
}

#[test]
fn warm_sync_refreshes_jsonrpc_modalities_for_an_existing_signed_in_catalog() {
    use nacho_contracts::acp_remote::{AcpHarnessAuthSpec, AcpModelDiscovery};
    use serde_json::json;

    let host = seed_signed_in_updatable_host();
    let mut harness = sample_harness();
    harness.auth = Some(AcpHarnessAuthSpec::default());
    harness.protocol = AcpProtocol::JsonRpcThreadStream;
    harness.launch.model_discovery = AcpModelDiscovery::JsonRpcModelList { args: Vec::new() };
    block_on(api::dispatch(
        &host,
        services::ACP_REMOTE,
        "register_harness",
        encode(&RegisterAcpHarnessReq { harness }).unwrap(),
    ))
    .unwrap();
    let mut catalog = single_model_catalog("same-id", "Same model");
    block_on(crate::models::save_cached_catalog(&host, "http", "demo-cli", &catalog)).unwrap();
    let mut status = block_on(crate::auth::load_cached_status(&host, "http", "demo-cli")).unwrap();
    status.checked_at_ms = None;
    block_on(crate::auth::save_cached_status(&host, &status)).unwrap();
    set_json_resp(&host.auth_response, serde_json::to_string(&status).unwrap());
    catalog.models[0].supports_audio = true;
    set_json_resp(&host.models_response, serde_json::to_string(&catalog).unwrap());

    block_on(crate::sync::handle_auto_check_event(&host, json!({}))).unwrap();

    let presets = host.registered_presets.lock().unwrap();
    assert!(presets["acp_demo-cli"].model_audio["same-id"]);
    assert_eq!(
        block_on(crate::models::load_cached_catalog(&host, "http", "demo-cli")),
        Some(catalog)
    );
}

#[test]
fn sync_stale_status_deduplicates_and_refreshes_warm_auth_and_versions() {
    use nacho_contracts::acp_remote::{AcpAuthState, AcpAuthStatus, ListAcpRemoteRes};

    let host = seed_signed_in_updatable_host();
    let stale_ts = crate::updates::now_epoch_ms().saturating_sub(crate::sync::AUTH_STALE_MS + 5_000);
    let stale_auth = AcpAuthStatus {
        harness_id: "demo-cli".to_owned(),
        host_id: "http".to_owned(),
        state: AcpAuthState::SignedIn,
        identity: Some("old@example.com".to_owned()),
        detail: Some("Signed in".to_owned()),
        checked_at_ms: Some(stale_ts),
    };
    block_on(crate::auth::save_cached_status(&host, &stale_auth)).unwrap();

    let first = block_on(api::dispatch(&host, services::ACP_REMOTE, "sync_stale_status", Value::Null))
        .unwrap();
    let second = block_on(api::dispatch(&host, services::ACP_REMOTE, "sync_stale_status", Value::Null))
        .unwrap();
    assert_eq!(first["scheduled"], true);
    assert_eq!(second["scheduled"], false);
    assert_eq!(second["deduped"], true);
    assert_eq!(host.scheduled_timers.lock().unwrap().len(), 1);

    configure_stale_sync_responses(&host);
    block_on(api::handle_event(
        &host,
        crate::manifest::AUTO_VERSION_CHECK_TOPIC,
        serde_json::json!({ "mode": "stale_status" }),
    ))
    .unwrap();

    let snap: ListAcpRemoteRes = serde_json::from_value(
        block_on(api::dispatch(&host, services::ACP_REMOTE, "list", Value::Null)).unwrap(),
    )
    .unwrap();
    assert_eq!(snap.auth_statuses[0].state, AcpAuthState::SignedOut);
    assert!(snap.version_statuses[0].update_available);
    assert_eq!(snap.version_statuses[0].installed_version.as_deref(), Some("2.1.341"));
    assert_eq!(snap.version_statuses[0].latest_version.as_deref(), Some("2.1.346"));

    let third = block_on(api::dispatch(&host, services::ACP_REMOTE, "sync_stale_status", Value::Null))
        .unwrap();
    assert_eq!(third["scheduled"], false);
    assert_eq!(third["stale"], false);
}

#[test]
fn non_turn_proxy_calls_use_empty_session_id_and_never_write_loop_status() {
    use nacho_contracts::acp_remote::{AcpAuthAttempt, AcpAuthChallengeKind, AcpAuthState, AcpHarnessAuthReq};

    let host = setup_ephemeral_host();
    set_json_resp(
        &host.auth_response,
        serde_json::to_string(&AcpAuthAttempt {
            attempt_id: "att-1".to_owned(),
            harness_id: "demo-cli".to_owned(),
            host_id: "custom".to_owned(),
            challenge_kind: AcpAuthChallengeKind::AwaitApproval,
            state: AcpAuthState::Pending,
            verification_url: Some("https://auth.example.com".to_owned()),
            user_code: None,
            identity: None,
            detail: None,
        })
        .unwrap(),
    );
    let harness_req = encode(&AcpHarnessAuthReq {
        harness_id: "demo-cli".to_owned(),
    })
    .unwrap();
    let _ = block_on(api::dispatch(&host, services::ACP_REMOTE, "start_auth", harness_req.clone())).unwrap();
    let _ = block_on(api::dispatch(&host, services::ACP_REMOTE, "install_harness", harness_req.clone())).unwrap();
    let _ = block_on(api::dispatch(&host, services::ACP_REMOTE, "list_integrations", harness_req.clone())).unwrap();
    let _ = block_on(api::dispatch(
        &host,
        services::ACP_REMOTE,
        "list_models",
        serde_json::json!({ "protocol": "acp:demo-cli" }),
    ))
    .unwrap();
    let _ = block_on(api::dispatch(&host, services::ACP_REMOTE, "check_health", Value::Null)).unwrap();

    let sids = host.ensure_session_ids.lock().unwrap().clone();
    assert!(!sids.is_empty());
    assert!(sids.iter().all(|s| s.is_empty()));
    let has_loop_status = host
        .kv
        .lock()
        .unwrap()
        .keys()
        .any(|(ns, _)| ns == "loop_status");
    assert!(!has_loop_status);
}

fn sample_version_status(
    id: &str,
    installed_ver: &str,
    latest_ver: &str,
    phase: nacho_contracts::acp_remote::AcpUpdatePhase,
) -> nacho_contracts::acp_remote::AcpHarnessVersionStatus {
    nacho_contracts::acp_remote::AcpHarnessVersionStatus {
        harness_id: id.to_owned(),
        host_id: "http".to_owned(),
        installed: true,
        installed_version: Some(installed_ver.to_owned()),
        latest_version: Some(latest_ver.to_owned()),
        update_available: true,
        phase,
        message: (phase == nacho_contracts::acp_remote::AcpUpdatePhase::Updating)
            .then(|| format!("Updating {id}...")),
        checked_at_ms: Some(crate::updates::now_epoch_ms()),
        updated_at_ms: None,
    }
}

#[test]
fn warm_version_probe_clears_interrupted_updating_phase_and_skips_already_current_reinstall() {
    use nacho_contracts::acp_remote::{
        AcpHarnessAuthReq, AcpHarnessVersionStatus, AcpProxyInstalledVersion,
        AcpProxyVersionsCheckRes, AcpUpdatePhase,
    };

    let host = setup_updatable_host();
    let stuck = BTreeMap::from([(
        "http:demo-cli".to_owned(),
        sample_version_status("demo-cli", "1.5.0", "2.0.0", AcpUpdatePhase::Updating),
    )]);
    block_on(crate::store::put(&host, crate::manifest::NAMESPACE, "version_statuses", &stuck))
        .unwrap();
    assert!(crate::updates::version_entry_is_stale(
        stuck.get("http:demo-cli"),
        crate::updates::now_epoch_ms(),
    ));

    set_json_resp(&host.upstream_response, r#"{"version":"2.0.0"}"#.to_owned());
    set_json_resp(
        &host.versions_response,
        serde_json::to_string(&AcpProxyVersionsCheckRes {
            versions: vec![AcpProxyInstalledVersion {
                harness_id: "demo-cli".to_owned(),
                installed: true,
                version: Some("2.0.0".to_owned()),
                detail: None,
            }],
        })
        .unwrap(),
    );

    block_on(api::handle_event(
        &host,
        crate::manifest::AUTO_VERSION_CHECK_TOPIC,
        serde_json::json!({ "mode": "stale_status" }),
    ))
    .unwrap();
    let after_probe = block_on(crate::updates::load_version_statuses(&host, "http"));
    assert_eq!(after_probe[0].phase, AcpUpdatePhase::Idle);
    assert_eq!(after_probe[0].message, None);
    assert_eq!(after_probe[0].installed_version.as_deref(), Some("2.0.0"));
    assert!(!after_probe[0].update_available);

    let req = encode(&AcpHarnessAuthReq {
        harness_id: "demo-cli".to_owned(),
    })
    .unwrap();
    let updated: AcpHarnessVersionStatus = serde_json::from_value(
        block_on(api::dispatch(&host, services::ACP_REMOTE, "update_harness", req)).unwrap(),
    )
    .unwrap();
    assert_eq!(updated.phase, AcpUpdatePhase::Succeeded);
    assert!(!updated.update_available);
    assert!(host.update_calls.lock().unwrap().is_empty());
}

#[test]
fn update_all_claims_each_cli_only_when_started_and_skips_already_current() {
    use nacho_contracts::acp_remote::{
        AcpHarnessVersionStatus, AcpProxyInstalledVersion, AcpProxyVersionsCheckRes, AcpUpdatePhase,
    };

    let host = setup_configured_host();
    let mut seeded = BTreeMap::new();
    for (id, label) in [("cli-a", "CLI A"), ("cli-b", "CLI B"), ("cli-c", "CLI C")] {
        let _ = block_on(api::dispatch(
            &host,
            services::ACP_REMOTE,
            "register_harness",
            encode(&RegisterAcpHarnessReq {
                harness: updatable_harness(id, label),
            })
            .unwrap(),
        ))
        .unwrap();
        seeded.insert(
            format!("http:{id}"),
            sample_version_status(id, "1.0.0", "2.0.0", AcpUpdatePhase::Idle),
        );
    }
    block_on(crate::store::put(&host, crate::manifest::NAMESPACE, "version_statuses", &seeded))
        .unwrap();
    set_json_resp(&host.upstream_response, r#"{"version":"2.0.0"}"#.to_owned());
    let probed = vec![
        ("cli-a", "2.0.0"),
        ("cli-b", "1.0.0"),
        ("cli-c", "1.0.0"),
    ]
    .into_iter()
    .map(|(id, ver)| AcpProxyInstalledVersion {
        harness_id: id.to_owned(),
        installed: true,
        version: Some(ver.to_owned()),
        detail: None,
    })
    .collect();
    set_json_resp(
        &host.versions_response,
        serde_json::to_string(&AcpProxyVersionsCheckRes { versions: probed }).unwrap(),
    );

    let results: Vec<AcpHarnessVersionStatus> = serde_json::from_value(
        block_on(api::dispatch(&host, services::ACP_REMOTE, "update_all_harnesses", Value::Null))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(results.len(), 3);
    assert!(results.iter().all(|r| r.phase == AcpUpdatePhase::Succeeded));
    assert_eq!(
        *host.update_calls.lock().unwrap(),
        vec!["cli-b".to_owned(), "cli-c".to_owned()]
    );
    let phases_seen = host.update_phases_seen.lock().unwrap().clone();
    assert_eq!(phases_seen[0].get("cli-b"), Some(&AcpUpdatePhase::Updating));
    assert_eq!(phases_seen[0].get("cli-c"), Some(&AcpUpdatePhase::Idle));
    assert_eq!(phases_seen[1].get("cli-c"), Some(&AcpUpdatePhase::Updating));
}

#[test]
fn disconnect_and_repeated_resume_only_read_the_original_operation() {
    let host = setup_configured_host();
    *host.recover_terminal.lock().unwrap() = true;
    *host.stream_error.lock().unwrap() = Some(HostError::new("transport", "dropped"));
    let req = sample_turn();
    for method in [
        "run_external_turn",
        "resume_external_turn",
        "run_external_turn",
    ] {
        let response = block_on(api::dispatch(
            &host,
            services::ACP_REMOTE,
            method,
            encode(&req).unwrap(),
        ))
        .unwrap();
        assert_eq!(response["answer"], "recovered");
    }
    assert_eq!(*host.stream_calls.lock().unwrap(), 1);
    assert_eq!(mcp_token_count(&host), 0);
    let key = (
        crate::manifest::NAMESPACE.to_owned(),
        "operation:sess-42".to_owned(),
    );
    let mut kv = host.kv.lock().unwrap();
    let receipt = kv.get_mut(&key).unwrap();
    assert_eq!(receipt["owner_epoch"], 3);
    assert_eq!(receipt["phase"], "completed");
    assert!(!receipt.to_string().contains("proxy-secret"));
    receipt["operation_id"] = Value::from("superseded");
    drop(kv);
    let err = block_on(api::dispatch(
        &host,
        services::ACP_REMOTE,
        "resume_external_turn",
        encode(&req).unwrap(),
    ))
    .unwrap_err();
    assert_eq!(err.code, "external_turn_interrupted");
    assert_eq!(*host.stream_calls.lock().unwrap(), 1);
}

#[test]
fn stale_operation_finish_preserves_new_owner_receipt() {
    let host = setup_configured_host();
    let req = sample_turn();
    let grant = block_on(crate::grant::acquire(
        &host,
        &req.session_id,
        Some("demo-cli"),
    ))
    .unwrap();
    let (old, _) = block_on(crate::operation::claim(&host, &req, &grant, None)).unwrap();
    let (current, attach) = block_on(crate::operation::claim(
        &host,
        &req,
        &grant,
        Some(old.clone()),
    ))
    .unwrap();
    assert!(attach);
    block_on(old.finish(&host, &req.session_id, true));
    let key = (
        crate::manifest::NAMESPACE.to_owned(),
        "operation:sess-42".to_owned(),
    );
    {
        let kv = host.kv.lock().unwrap();
        let stored = kv.get(&key).unwrap();
        assert_eq!(stored["owner_epoch"], 2);
        assert_eq!(stored["phase"], "reattaching");
    }
    block_on(current.finish(&host, &req.session_id, true));
    let kv = host.kv.lock().unwrap();
    let stored = kv.get(&key).unwrap();
    assert_eq!(stored["owner_epoch"], 2);
    assert_eq!(stored["phase"], "completed");
}

#[test]
fn cloud_renders_only_local_projection_and_reflects_pool_updates() {
    use crate::manifest::UI_SERVICE;
    use serde_json::json;

    let host = FakeHost::default();
    block_on(crate::store::put(&host, "runtimes", "default", &"cloud")).unwrap();
    assert!(render_slot(&host, "sidebar_footer").is_null());
    assert!(host.remote_calls.lock().unwrap().is_empty());
    let mut projection = json!({
        "active_host_id":"remote","idle_timeout_secs":120,
        "hosts":[{"id":"remote","label":"Remote host","service":"fixture","plugin_id":"test",
            "icon":"","description":"","readiness":"ready"}],
        "harnesses":[updatable_harness("demo-cli","Demo CLI")],
        "version_statuses":[{"host_id":"remote","harness_id":"demo-cli","installed":true,
            "installed_version":"1.0.0","latest_version":"2.0.0","update_available":true}]
    });
    let refresh = |method: &str, state: &Value| {
        *host.pool_projection.lock().unwrap() = state.clone();
        let service = if method == "ui_action" { UI_SERVICE } else { services::ACP_REMOTE };
        let result = block_on(api::dispatch(&host, service, method, Value::Null)).unwrap();
        if method != "list" {
            assert_eq!(result, json!({"ok":true}));
        }
        assert_eq!(host.remote_calls.lock().unwrap().drain(..).collect::<Vec<_>>(), ["pool_operation"]);
    };
    refresh("list", &projection);
    assert!(render_slot(&host, "settings:acp-agents").to_string().contains("Remote host"));
    assert!(render_slot(&host, "sidebar_footer").is_null());
    assert!(render_slot(&host, "sidebar_footer_compact").is_null());
    projection["dismissed"] = json!({"demo-cli":"2.0.0"});
    refresh("ui_action", &projection);
    assert!(render_slot(&host, "sidebar_footer").is_null());
    projection["version_statuses"][0]["latest_version"] = json!("3.0.0");
    refresh("check_versions", &projection);
    assert!(render_slot(&host, "sidebar_footer").is_null());
    projection["version_statuses"][0]["update_available"] = json!(false);
    refresh("update_harness", &projection);
    assert!(render_slot(&host, "sidebar_footer_compact").is_null());
    projection["hosts"][0]["label"] = json!("Updated host");
    refresh("sync_stale_status", &projection);
    assert!(render_slot(&host, "settings:acp-agents").to_string().contains("Updated host"));
    assert!(host.remote_calls.lock().unwrap().is_empty());
    let result = block_on(api::dispatch(&host, services::ACP_REMOTE, "list", Value::Null)).unwrap();
    assert_eq!(result, projection);
    assert!(host.remote_calls.lock().unwrap().is_empty());
}

#[test]
fn cloud_list_retains_harnesses_on_timeout_and_refreshes_after_mutation() {
    use serde_json::json;

    let host = FakeHost::default();
    block_on(crate::store::put(&host, "runtimes", "default", &"cloud")).unwrap();
    let list = |input| block_on(api::dispatch(&host, services::ACP_REMOTE, "list", input));
    let mut snapshot = json!({
        "active_host_id":"remote", "idle_timeout_secs":120, "hosts":[],
        "harnesses":[updatable_harness("one", "First"), updatable_harness("two", "Second")],
        "catalogs":{"one":{"models":[]}}, "dismissed":{"two":"2.0.0"}
    });
    *host.pool_projection.lock().unwrap() = snapshot.clone();
    assert_eq!(list(Value::Null).unwrap(), snapshot);
    *host.pool_error.lock().unwrap() = Some(HostError::new("kernel", "pool_operation timed out"));
    assert_eq!(list(Value::Null).unwrap(), snapshot);
    assert_eq!(host.remote_calls.lock().unwrap().len(), 1);
    assert_eq!(list(json!({"refresh":true})).unwrap(), snapshot);
    assert_eq!(host.remote_calls.lock().unwrap().len(), 2);
    {
        let mut kv = host.kv.lock().unwrap();
        let (_, entry) = kv.iter_mut().find(|((_, key), _)| key.starts_with("cloud_list:")).unwrap();
        entry["fetched_ms"] = json!(1);
    }
    assert_eq!(list(Value::Null).unwrap(), snapshot);
    assert_eq!(host.remote_calls.lock().unwrap().len(), 3);

    snapshot["harnesses"][0]["label"] = json!("Updated");
    *host.pool_projection.lock().unwrap() = snapshot.clone();
    block_on(api::dispatch(&host, services::ACP_REMOTE, "check_versions", json!({"force":true})))
        .unwrap();
    assert_eq!(list(Value::Null).unwrap(), snapshot);
    assert_eq!(host.remote_calls.lock().unwrap().len(), 4);

    *host.pool_projection.lock().unwrap() = json!({"active_host_id":"remote","idle_timeout_secs":120});
    block_on(api::dispatch(&host, services::ACP_REMOTE, "start_auth", Value::Null)).unwrap();
    assert_eq!(list(Value::Null).unwrap(), snapshot);
    assert_eq!(host.remote_calls.lock().unwrap().len(), 6);
    let targets = json!({"cloud":{"inventory":{"endpoint":"different"}}});
    block_on(crate::store::put(&host, "runtimes", "targets", &targets)).unwrap();
    assert_eq!(list(Value::Null).unwrap_err().code, "kernel");
    assert!(block_on(crate::cloud::cached(&host, "cloud")).unwrap().is_none());
}

mod complete;
mod minimum;
mod perf;
mod updates;

#[test]
fn managed_cli_conflict_defers_without_losing_the_available_update() {
    use nacho_contracts::acp_remote::AcpUpdatePhase;
    use serde_json::json;

    let host = setup_updatable_host();
    let available = sample_version_status("demo-cli", "1.0.0", "2.0.0", AcpUpdatePhase::Idle);
    let statuses = BTreeMap::from([("http:demo-cli", available)]);
    block_on(crate::store::put(
        &host,
        crate::manifest::NAMESPACE,
        "version_statuses",
        &statuses,
    ))
    .unwrap();
    *host.update_response.lock().unwrap() = Some(HttpResponse {
        status: 409,
        headers: BTreeMap::new(),
        body: String::new(),
    });
    let action = |method| {
        block_on(api::dispatch(
            &host,
            crate::manifest::UPDATE_SERVICE,
            method,
            json!({"id":"demo-cli","background":true}),
        ))
        .unwrap()
    };
    assert_eq!(action("list")[0]["auto_update"], true);
    let result = action("apply");
    assert_eq!(result["outcome"], "deferred_busy");
    assert_eq!(result["ok"], true);
    assert_eq!(host.update_calls.lock().unwrap().len(), 1);
    assert_eq!(action("list")[0]["status"], "available");
    assert_eq!(action("list")[0]["can_apply"], true);
}

fn expire_acp_cloud_cache(host: &FakeHost) {
    let mut kv = host.kv.lock().unwrap();
    let (_, entry) = kv
        .iter_mut()
        .find(|((_, key), _)| key.starts_with("cloud_list:"))
        .unwrap();
    entry["fetched_ms"] = serde_json::json!(1);
}

fn pop_acp_timer(host: &FakeHost, expected_topic: &str) -> nacho_contracts::timer::ScheduleTimerReq {
    let timer = host.scheduled_timer_reqs.lock().unwrap().remove(0);
    assert_eq!(timer.delay_ms, 10);
    assert_eq!(timer.topic, expected_topic);
    timer
}

#[test]
fn cloud_cached_only_swr_returns_stale_and_emits_only_when_changed() {
    use serde_json::json;

    let host = FakeHost::default();
    block_on(crate::store::put(&host, "runtimes", "default", &"cloud")).unwrap();
    let list = |input| block_on(api::dispatch(&host, services::ACP_REMOTE, "list", input)).unwrap();
    let snapshot = json!({
        "active_host_id":"remote", "idle_timeout_secs":120, "hosts":[],
        "harnesses":[updatable_harness("one", "First")],
        "catalogs":{"one":{"models":[]}}, "dismissed":{}
    });
    let mut updated = snapshot.clone();
    updated["harnesses"][0]["label"] = json!("First Updated");
    *host.pool_projection.lock().unwrap() = snapshot.clone();

    assert_eq!(list(Value::Null), snapshot);
    assert_eq!(list(json!({"cached_only": true})), snapshot);
    assert_eq!(host.remote_calls.lock().unwrap().len(), 1);
    assert!(host.scheduled_timer_reqs.lock().unwrap().is_empty());

    expire_acp_cloud_cache(&host);
    assert_eq!(list(json!({"cached_only": true})), snapshot);
    assert_eq!(host.remote_calls.lock().unwrap().len(), 1);
    let timer = pop_acp_timer(&host, crate::manifest::REFRESH_CLOUD_LIST_TOPIC);

    host.emitted.lock().unwrap().clear();
    block_on(api::handle_event(&host, &timer.topic, timer.payload)).unwrap();
    assert_eq!(host.remote_calls.lock().unwrap().len(), 2);
    assert!(host.emitted.lock().unwrap().is_empty());

    expire_acp_cloud_cache(&host);
    *host.pool_projection.lock().unwrap() = updated.clone();
    assert_eq!(list(json!({"cached_only": true})), snapshot);
    let timer2 = pop_acp_timer(&host, crate::manifest::REFRESH_CLOUD_LIST_TOPIC);
    block_on(api::handle_event(&host, &timer2.topic, timer2.payload)).unwrap();
    assert_eq!(host.remote_calls.lock().unwrap().len(), 3);
    assert_eq!(
        host.emitted.lock().unwrap().as_slice(),
        [topics::UPDATES_CHANGED, topics::UI_UPDATED]
    );
    assert_eq!(list(json!({"cached_only": true})), updated);
}

#[test]
fn cloud_cached_only_on_cold_cache_returns_empty_and_schedules_refresh() {
    use nacho_contracts::acp_remote::ListAcpRemoteRes;
    use serde_json::json;

    let host = FakeHost::default();
    block_on(crate::store::put(&host, "runtimes", "default", &"cloud")).unwrap();
    let live = json!({
        "active_host_id":"remote", "idle_timeout_secs":120, "hosts":[],
        "harnesses":[updatable_harness("one", "First")],
        "catalogs":{}, "dismissed":{}
    });
    *host.pool_projection.lock().unwrap() = live.clone();

    let cold = block_on(api::dispatch(
        &host,
        services::ACP_REMOTE,
        "list",
        json!({"cached_only": true}),
    ))
    .unwrap();
    let parsed: ListAcpRemoteRes = serde_json::from_value(cold).unwrap();
    assert!(parsed.hosts.is_empty() && parsed.harnesses.is_empty());
    assert!(host.remote_calls.lock().unwrap().is_empty());

    let timer = pop_acp_timer(&host, crate::manifest::REFRESH_CLOUD_LIST_TOPIC);
    block_on(api::handle_event(&host, &timer.topic, timer.payload)).unwrap();
    assert_eq!(host.remote_calls.lock().unwrap().len(), 1);
    assert_eq!(
        host.emitted.lock().unwrap().as_slice(),
        [topics::UPDATES_CHANGED, topics::UI_UPDATED]
    );
    let cached = block_on(api::dispatch(
        &host,
        services::ACP_REMOTE,
        "list",
        json!({"cached_only": true}),
    ))
    .unwrap();
    assert_eq!(cached, live);
}

#[test]
fn cloud_sync_stale_status_defer_schedules_timer_and_runs_on_event() {
    use serde_json::json;

    let host = FakeHost::default();
    block_on(crate::store::put(&host, "runtimes", "default", &"cloud")).unwrap();
    let projection = json!({
        "active_host_id":"remote", "idle_timeout_secs":120,
        "hosts":[{"id":"remote","label":"Remote host","service":"fixture","plugin_id":"test",
            "icon":"","description":"","readiness":"ready"}],
        "harnesses":[updatable_harness("demo-cli", "Demo CLI")],
        "catalogs":{}, "dismissed":{}
    });
    *host.pool_projection.lock().unwrap() = projection.clone();

    let res = block_on(api::dispatch(
        &host,
        services::ACP_REMOTE,
        "sync_stale_status",
        json!({"defer": true}),
    ))
    .unwrap();
    assert_eq!(res["scheduled"], true);
    assert!(host.remote_calls.lock().unwrap().is_empty());
    let timer = pop_acp_timer(&host, crate::manifest::SYNC_STALE_STATUS_TOPIC);
    assert!(timer.payload.get("defer").is_none());

    block_on(api::handle_event(&host, &timer.topic, timer.payload)).unwrap();
    assert_eq!(host.remote_calls.lock().unwrap().as_slice(), ["pool_operation"]);
    let cached = block_on(api::dispatch(
        &host,
        services::ACP_REMOTE,
        "list",
        json!({"cached_only": true}),
    ))
    .unwrap();
    assert_eq!(cached, projection);
}

#[test]
fn cloud_mode_lifecycle_never_clobbers_providers_with_local_missing() {
    use nacho_contracts::acp_remote::UnregisterAcpHarnessReq;
    use nacho_contracts::providers::{KeySource, ProviderPreset};
    use serde_json::json;

    let host = FakeHost::default();
    block_on(crate::store::put(&host, "runtimes", "default", &"cloud")).unwrap();
    let mut harness = sample_harness();
    harness.auth = Some(serde_json::from_value(json!({"login_args":["login"]})).unwrap());
    let preset = api::preset_for_harness(&harness, None, true, true);
    block_on(crate::store::put(&host, "providers_reg", &preset.id, &preset)).unwrap();
    *host.preset.lock().unwrap() = Some(preset.clone());

    block_on(api::mount(&host)).unwrap();
    let reg = encode(&RegisterAcpHarnessReq { harness: harness.clone() }).unwrap();
    block_on(api::dispatch(&host, services::ACP_REMOTE, "register_harness", reg)).unwrap();
    let unreg = encode(&UnregisterAcpHarnessReq { id: harness.id.clone() }).unwrap();
    block_on(api::dispatch(&host, services::ACP_REMOTE, "unregister_harness", unreg)).unwrap();
    assert_eq!(host.preset.lock().unwrap().as_ref().unwrap().key_source, KeySource::NotRequired);

    *host.pool_projection.lock().unwrap() = json!({
        "active_host_id":"remote", "idle_timeout_secs":120,
        "hosts":[{"id":"remote","label":"Remote host","service":"fixture","plugin_id":"test",
            "icon":"","description":"","enabled":true,"readiness":"ready"}],
        "harnesses":[harness],
        "auth_statuses":[{"harness_id":"demo-cli","state":"signed_in","detail":"ok"}],
        "catalogs":{}, "dismissed":{}, "fast_text_ready":true
    });
    let timer = pop_acp_timer(&host, crate::manifest::REFRESH_CLOUD_LIST_TOPIC);
    block_on(api::handle_event(&host, &timer.topic, timer.payload)).unwrap();

    for kind in ["sync_pull", "runtimes"] {
        let missing = ProviderPreset { key_source: KeySource::Missing, ..preset.clone() };
        block_on(crate::store::put(&host, "providers_reg", &preset.id, &missing)).unwrap();
        *host.preset.lock().unwrap() = None;
        block_on(api::handle_event(&host, topics::UI_UPDATED, json!({"kind":kind}))).unwrap();
        let reprojected = host.preset.lock().unwrap().clone().unwrap();
        assert_eq!((reprojected.id, reprojected.key_source), (preset.id.clone(), KeySource::NotRequired));
    }
}


fn cloud_test_harness(id: &str, label: &str, enabled: bool) -> Value {
    let mut harness = sample_harness();
    harness.id = id.to_owned();
    harness.label = label.to_owned();
    harness.command = id.to_owned();
    harness.enabled = enabled;
    serde_json::to_value(harness).unwrap()
}

fn cloud_cold_projection() -> Value {
    serde_json::json!({
        "active_host_id": "remote",
        "idle_timeout_secs": 120,
        "hosts": [{
            "id": "remote", "label": "Remote host", "service": "fixture",
            "plugin_id": "test", "icon": "", "description": "",
            "enabled": true, "readiness": "ready"
        }],
        "harnesses": [
            cloud_test_harness("claude", "Claude", true),
            cloud_test_harness("codex", "Codex", true),
            cloud_test_harness("opencode", "OpenCode", true),
            cloud_test_harness("vibe", "Vibe", true),
            cloud_test_harness("disabled", "Disabled", false)
        ],
        "catalogs": {
            "claude": {
                "models": [{"id": "claude-opus", "label": "Claude Opus", "reasoning_levels": ["low", "high"]}],
                "available_modes": ["supervised", "full_access"]
            },
            "codex": {"models": [{"id": "gpt-5", "label": "GPT-5", "reasoning_options": [
                {"value": "turbo", "label": "Max Harness"}
            ]}]},
            "opencode": {"models": [{"id": "opencode-pro", "label": "OpenCode Pro"}]},
            "vibe": {"models": [{"id": "vibe-max", "label": "Vibe Max"}]}
        },
        "dismissed": {},
        "fast_text_ready": true
    })
}

fn assert_reconciled_cloud_presets(host: &FakeHost) {
    let presets = host.registered_presets.lock().unwrap().clone();
    for id in ["claude", "codex", "opencode", "vibe"] {
        assert!(presets.contains_key(&format!("acp_{id}")));
    }
    assert!(!presets.contains_key("acp_disabled"));
    assert!(!presets.contains_key("acp_removed"));
    let claude = presets.get("acp_claude").unwrap();
    assert_eq!(claude.models, vec!["claude-opus"]);
    assert_eq!(
        claude.model_reasoning_levels.get("claude-opus"),
        Some(&vec![
            nacho_contracts::llm::ReasoningEffort::Low,
            nacho_contracts::llm::ReasoningEffort::High
        ])
    );
    let codex = presets.get("acp_codex").unwrap();
    assert_eq!(
        codex.model_reasoning_levels.get("gpt-5"),
        Some(&Vec::new())
    );
    let codex_options = codex.model_reasoning_options.get("gpt-5").unwrap();
    assert_eq!(codex_options[0].value, "turbo");
    assert_eq!(codex_options[0].label(), "Max Harness");
    assert_eq!(
        claude.supported_permission_modes,
        vec![
            nacho_contracts::llm::PermissionMode::Supervised,
            nacho_contracts::llm::PermissionMode::FullAccess
        ]
    );
    let calls = host.provider_calls.lock().unwrap().clone();
    assert!(calls.contains(&"unregister:acp_disabled".to_owned()));
    assert!(calls.contains(&"unregister:acp_removed".to_owned()));
}

#[test]
fn cloud_cold_list_fetches_catalogs_and_reconciles_harness_presets() {
    use serde_json::json;

    let host = FakeHost::default();
    block_on(crate::store::put(&host, "runtimes", "default", &"cloud")).unwrap();
    for (id, label) in [("disabled", "Disabled"), ("removed", "Removed")] {
        let mut harness = sample_harness();
        harness.id = id.to_owned();
        harness.label = label.to_owned();
        let preset = api::preset_for_harness(&harness, None, true, true);
        block_on(crate::store::put(&host, "providers_reg", &preset.id, &preset)).unwrap();
    }
    let projection = cloud_cold_projection();
    *host.pool_projection.lock().unwrap() = projection.clone();
    let listed = block_on(api::dispatch(
        &host,
        services::ACP_REMOTE,
        "list",
        Value::Null,
    ))
    .unwrap();
    assert_eq!(listed, projection);
    assert_eq!(host.remote_calls.lock().unwrap().as_slice(), ["pool_operation"]);
    assert_eq!(
        host.pool_inputs.lock().unwrap()[0]["input"]["include_catalogs"],
        json!(true)
    );
    assert_reconciled_cloud_presets(&host);
    let _ = block_on(api::dispatch(
        &host,
        services::ACP_REMOTE,
        "list",
        Value::Null,
    ))
    .unwrap();
    assert_eq!(host.remote_calls.lock().unwrap().len(), 1);
}

#[test]
fn cloud_mount_cold_fetches_and_registers_provider_presets() {
    use serde_json::json;

    let host = FakeHost::default();
    block_on(crate::store::put(&host, "runtimes", "default", &"cloud")).unwrap();
    let projection = json!({
        "active_host_id": "remote",
        "idle_timeout_secs": 120,
        "hosts": [{
            "id": "remote", "label": "Remote host", "service": "fixture",
            "plugin_id": "test", "icon": "", "description": "",
            "enabled": true, "readiness": "ready"
        }],
        "harnesses": [sample_harness()],
        "catalogs": {"demo-cli": {"models": [{"id": "demo-live", "label": "Demo Live"}]}},
        "dismissed": {},
        "fast_text_ready": true
    });
    *host.pool_projection.lock().unwrap() = projection;
    block_on(api::mount(&host)).unwrap();
    assert_eq!(
        host.remote_calls.lock().unwrap().as_slice(),
        ["pool_operation"]
    );
    let presets = host.registered_presets.lock().unwrap().clone();
    assert_eq!(presets["acp_demo-cli"].models, vec!["demo-live"]);
}

#[test]
fn delegated_child_grant_routes_mcp_callback_to_root_session() {
    use serde_json::json;

    let host = FakeHost::default();
    let child_grant: crate::grant::Grant = serde_json::from_value(json!({
        "endpoint": {
            "host_id": "remote",
            "endpoint_url": "https://acp.example.com",
            "headers": {},
            "ephemeral": false
        },
        "idle_timeout_secs": 60,
        "mcp_public_base_url": "https://worker.example.com",
        "root_session_id": "root-1"
    }))
    .unwrap();
    let child = block_on(crate::stream::mint_mcp_binding(
        &host,
        Some("https://worker.example.com"),
        "child-1",
        child_grant.mcp_root_session_id(),
        "op-child",
    ))
    .unwrap();
    assert_eq!(
        child.url,
        "https://worker.example.com/sessions/root-1/mcp?child=child-1"
    );
    let root_grant: crate::grant::Grant = serde_json::from_value(json!({
        "endpoint": {
            "host_id": "remote",
            "endpoint_url": "https://acp.example.com",
            "headers": {},
            "ephemeral": false
        },
        "idle_timeout_secs": 60,
        "mcp_public_base_url": "https://worker.example.com",
        "mcp_root_session_id": "root-1"
    }))
    .unwrap();
    let root = block_on(crate::stream::mint_mcp_binding(
        &host,
        Some("https://worker.example.com"),
        "root-1",
        root_grant.mcp_root_session_id(),
        "op-root",
    ))
    .unwrap();
    assert_eq!(root.url, "https://worker.example.com/sessions/root-1/mcp");
    let legacy = block_on(crate::stream::mint_mcp_binding(
        &host,
        Some("https://worker.example.com"),
        "root-2",
        None,
        "op-legacy",
    ))
    .unwrap();
    assert_eq!(legacy.url, "https://worker.example.com/sessions/root-2/mcp");
}

#[test]
fn cancel_requested_cancels_only_active_acp_operations() {
    use serde_json::json;

    let host = setup_configured_host();
    let request = json!({ "session_id": "sess-42" });
    block_on(api::handle_event(
        &host,
        topics::AGENT_CANCEL_REQUESTED,
        request.clone(),
    ))
    .unwrap();
    assert!(host.http_requests.lock().unwrap().is_empty());

    let key = (
        crate::manifest::NAMESPACE.to_owned(),
        "operation:sess-42".to_owned(),
    );
    host.kv
        .lock()
        .unwrap()
        .insert(key.clone(), json!({ "phase": "completed" }));
    block_on(api::handle_event(
        &host,
        topics::AGENT_CANCEL_REQUESTED,
        request.clone(),
    ))
    .unwrap();
    assert!(host.http_requests.lock().unwrap().is_empty());

    host.kv
        .lock()
        .unwrap()
        .insert(key, json!({ "phase": "dispatching", "turn_id": 3 }));
    block_on(api::handle_event(
        &host,
        topics::AGENT_CANCEL_REQUESTED,
        request,
    ))
    .unwrap();
    let requests = host.http_requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].0,
        "https://acp.example.com/v1/sessions/sess-42/cancel"
    );
    assert_eq!(requests[0].1, Some(json!({})));
}

#[test]
fn steering_uses_a_session_grant_only_for_the_active_turn() {
    use serde_json::json;
    let host = setup_configured_host();
    block_on(crate::store::put(&host, "runtimes", "default", &"pool")).unwrap();
    host.kv.lock().unwrap().insert(
        (
            crate::manifest::NAMESPACE.into(),
            "operation:sess-42".into(),
        ),
        json!({"phase":"running","turn_id":3}),
    );
    for turn_id in [2, 3] {
        let input = json!({"session_id":"sess-42","turn_id":turn_id,"id":"pending",
            "prompt":"redirect","images":[]});
        let response = block_on(api::dispatch(
            &host,
            services::ACP_REMOTE,
            "steer_external_turn",
            input.clone(),
        ))
        .unwrap();
        assert_eq!(response["accepted"], turn_id == 3);
        if turn_id == 3 {
            let requests = host.http_requests.lock().unwrap();
            assert_eq!(requests.len(), 1);
            assert_eq!(
                requests[0].0,
                "https://session.example.com/v1/sessions/sess-42/steer"
            );
            assert_eq!(requests[0].1, Some(input));
        }
    }
    assert_eq!(
        *host.remote_calls.lock().unwrap(),
        ["acp_grant", "request", "acp_release"]
    );
}

#[test]
fn cancel_requested_routes_to_the_pool_that_owns_the_turn() {
    use serde_json::json;

    let host = setup_configured_host();
    block_on(crate::store::put(&host, "runtimes", "default", &"pool")).unwrap();
    host.kv.lock().unwrap().insert(
        (
            crate::manifest::NAMESPACE.into(),
            "operation:sess-42".into(),
        ),
        json!({"phase":"running","turn_id":3}),
    );
    for turn_id in [2, 3] {
        block_on(api::handle_event(
            &host,
            topics::AGENT_CANCEL_REQUESTED,
            json!({"session_id":"sess-42","turn_id":turn_id}),
        ))
        .unwrap();
    }
    assert!(host.http_requests.lock().unwrap().is_empty());
    let calls = host.pool_inputs.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["method"], "cancel_session");
    assert_eq!(
        calls[0]["input"],
        json!({"session_id":"sess-42","turn_id":3})
    );
    assert_eq!(calls[0]["include_acp_projection"], false);
}

#[test]
fn cancellation_during_endpoint_startup_skips_the_proxy_and_settles_receipt() {
    let host = setup_configured_host();
    block_on(crate::store::put(&host, "loop_cancel", "sess-42", &true)).unwrap();
    let err = block_on(api::dispatch(
        &host,
        services::ACP_REMOTE,
        "run_external_turn",
        encode(&sample_turn()).unwrap(),
    ))
    .unwrap_err();
    assert_eq!(err.code, "cancelled");
    assert_eq!(*host.stream_calls.lock().unwrap(), 0);
    assert!(block_on(crate::operation::active_turn(&host, "sess-42")).is_none());
}

#[test]
fn host_restart_interrupted_operation_continues_on_persisted_external_session() {
    let host = setup_configured_host();
    block_on(api::remember_external_session_id(
        &host,
        "sess-42",
        "demo-cli",
        "ext-persisted",
    ));
    let mut initial = sample_turn();
    initial.fresh = false;
    *host.stream_queue.lock().unwrap() = vec![
        Err(HostError::new("http_timeout", "SSE stream stalled after 45s without data")),
        Ok(HttpResponse {
            status: 200,
            headers: BTreeMap::new(),
            body: "data: {\"type\":\"done\",\"answer\":\"continued cleanly\",\"external_session_id\":\"ext-persisted\"}\n\n".to_owned(),
        }),
    ];
    *host.operation_responses.lock().unwrap() = vec![
        Err(HostError::new("network", "host rebooting")),
        Ok(HttpResponse {
            status: 200,
            headers: BTreeMap::new(),
            body: serde_json::json!({
                "operation_id": "{{operation_id}}",
                "phase": "terminal",
                "receipt": {"type": "error", "message": "Proxy operation interrupted"}
            })
            .to_string(),
        }),
    ];
    let first_err = block_on(api::dispatch(
        &host,
        services::ACP_REMOTE,
        "run_external_turn",
        encode(&initial).unwrap(),
    ))
    .unwrap_err();
    assert_eq!(first_err.code, "http_timeout");
    assert_eq!(mcp_token_count(&host), 0);

    let mut resume_req = initial.clone();
    resume_req.prompt = "Continue finishing the task.".to_owned();
    let res = block_on(api::dispatch(
        &host,
        services::ACP_REMOTE,
        "resume_external_turn",
        encode(&resume_req).unwrap(),
    ))
    .unwrap();
    assert_eq!(res["answer"], "continued cleanly");
    assert_eq!(*host.stream_calls.lock().unwrap(), 2);
    assert_eq!(mcp_token_count(&host), 0);
    let last = host.last_proxy_req.lock().unwrap().clone().unwrap();
    assert_eq!(last.external_session_id.as_deref(), Some("ext-persisted"));
    assert_eq!(last.prompt, "Continue finishing the task.");
}

#[test]
fn resume_recovery_refreshes_stale_ephemeral_endpoint_without_replaying_turn() {
    let host = setup_ephemeral_host();
    *host.stream_error.lock().unwrap() = Some(HostError::new(
        "http_timeout",
        "SSE stream stalled after 45s without data",
    ));
    *host.operation_responses.lock().unwrap() = vec![
        Err(HostError::new("network", "initial probe timeout")),
        Ok(HttpResponse {
            status: 503,
            headers: BTreeMap::new(),
            body: "stale route".to_owned(),
        }),
    ];
    *host.recover_terminal.lock().unwrap() = true;

    let first_err = block_on(api::dispatch(
        &host,
        services::ACP_REMOTE,
        "run_external_turn",
        encode(&sample_turn()).unwrap(),
    ))
    .unwrap_err();
    assert_eq!(first_err.code, "http_timeout");
    assert_eq!(*host.ensure_refresh_flags.lock().unwrap(), vec![false]);

    let res = block_on(api::dispatch(
        &host,
        services::ACP_REMOTE,
        "resume_external_turn",
        encode(&sample_turn()).unwrap(),
    ))
    .unwrap();
    assert_eq!(res["answer"], "recovered");
    assert_eq!(*host.stream_calls.lock().unwrap(), 1);
    assert_eq!(
        *host.ensure_refresh_flags.lock().unwrap(),
        vec![false, false, true]
    );
    assert_eq!(mcp_token_count(&host), 0);
}

#[test]
fn continuation_receipt_can_be_recovered_on_subsequent_retry() {
    let host = setup_configured_host();
    block_on(api::remember_external_session_id(
        &host,
        "sess-42",
        "demo-cli",
        "ext-persisted",
    ));
    let mut initial = sample_turn();
    initial.fresh = false;
    *host.stream_queue.lock().unwrap() = vec![
        Err(HostError::new("http_timeout", "initial stall")),
        Err(HostError::new("http_timeout", "continuation stall")),
    ];
    *host.operation_responses.lock().unwrap() = vec![
        Err(HostError::new("network", "rebooting after initial")),
        Ok(HttpResponse {
            status: 200,
            headers: BTreeMap::new(),
            body: serde_json::json!({
                "operation_id": "{{operation_id}}",
                "phase": "terminal",
                "receipt": {"type": "error", "message": "Proxy operation interrupted"}
            })
            .to_string(),
        }),
        Err(HostError::new("network", "transient probe failure")),
    ];
    *host.recover_terminal.lock().unwrap() = true;

    let first_err = block_on(api::dispatch(
        &host,
        services::ACP_REMOTE,
        "run_external_turn",
        encode(&initial).unwrap(),
    ))
    .unwrap_err();
    assert_eq!(first_err.code, "http_timeout");

    let mut resume_req = initial.clone();
    resume_req.prompt = "Continue finishing the task.".to_owned();
    let second_err = block_on(api::dispatch(
        &host,
        services::ACP_REMOTE,
        "resume_external_turn",
        encode(&resume_req).unwrap(),
    ))
    .unwrap_err();
    assert_eq!(second_err.code, "http_timeout");

    let recovered = block_on(api::dispatch(
        &host,
        services::ACP_REMOTE,
        "resume_external_turn",
        encode(&resume_req).unwrap(),
    ))
    .unwrap();
    assert_eq!(recovered["answer"], "recovered");
    assert_eq!(*host.stream_calls.lock().unwrap(), 2);
}

#[test]
fn claim_continuation_keeps_live_grant_lease_when_ticket_is_unchanged() {
    let host = setup_configured_host();
    let req = sample_turn();
    let grant: crate::grant::Grant = serde_json::from_value(serde_json::json!({
        "deployment_id": "pool-1",
        "endpoint": {
            "host_id": "boat",
            "endpoint_url": "https://acp.example.com",
            "headers": {},
            "ephemeral": true
        },
        "ticket": {
            "vm": "bx_1",
            "generation": 1,
            "operation_id": 42
        },
        "harness": sample_harness(),
        "idle_timeout_secs": 60,
        "mcp_public_base_url": null
    }))
    .unwrap();
    let (initial, attach) = block_on(crate::operation::claim(&host, &req, &grant, None)).unwrap();
    assert!(!attach);
    let proxy_req: AcpProxyTurnReq = serde_json::from_value(serde_json::json!({
        "session_id": req.session_id,
        "turn_id": req.turn_id,
        "prompt": "Continue",
        "harness": sample_harness()
    }))
    .unwrap();
    let next = block_on(crate::operation::claim_continuation(
        &host, &proxy_req, &grant, &initial,
    ))
    .unwrap();
    assert_ne!(next.operation_id, initial.operation_id);
    assert!(
        !host
            .remote_calls
            .lock()
            .unwrap()
            .iter()
            .any(|call| call == "acp_release"),
        "claim_continuation must not release the active grant lease"
    );
}

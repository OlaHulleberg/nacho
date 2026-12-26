#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::Mutex;

use nacho_contracts::acp_remote::{
    AcpHarnessLaunchSpec, AcpHarnessProfile, AcpHostEndpoint, AcpProtocol, AcpProxyTurnReq,
    AcpRemoteConfig, AcpStaticEndpointConfig, RegisterAcpHarnessReq,
};
use nacho_contracts::agent::ExternalTurnReq;
use nacho_contracts::http::{HttpResponse, HttpStreamReq, SseDeltaExtractor};
use nacho_contracts::llm::ModelConfig;
use nacho_contracts::services;
use nacho_contracts::storage::{
    KvDeleteReq, KvEntry, KvGetReq, KvGetRes, KvListReq, KvListRes, KvPutReq,
};
use serde_json::{Value, json};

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
    proxy_api: Mutex<Option<u64>>,
    remote_calls: Mutex<Vec<String>>,
    pool_inputs: Mutex<Vec<Value>>,
    pool_raw_response: Mutex<Option<Value>>,
    pool_projection: Mutex<Value>,
    pool_error: Mutex<Option<HostError>>,
    kv: Mutex<BTreeMap<(String, String), Value>>,
    appended: Mutex<Vec<Value>>,
    emitted: Mutex<Vec<String>>,
    emitted_data: Mutex<Vec<(String, Value)>>,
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
    last_control: Mutex<Option<nacho_contracts::http::HttpRequest>>,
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
            status: if req.url.starts_with("https://expired.example.com") { 401 } else { 200 },
            headers: BTreeMap::new(),
            body: r#"{"accepted":true}"#.into(),
        })
    }

    fn handle_http_request(&self, input: Value) -> Result<Value, HostError> {
        let req: nacho_contracts::http::HttpRequest = serde_json::from_value(input).unwrap();
        self.record_http_request(&req);
        if let Some(api) = *self.proxy_api.lock().unwrap() {
            let body = if req.url.ends_with("/health") {
                json!({"proxy_api":api})
            } else {
                *self.last_control.lock().unwrap() = Some(req.clone());
                json!({"paused":true,"cancelled":true})
            };
            return encode(&HttpResponse {
                status: 200,
                headers: Default::default(),
                body: body.to_string(),
            });
        }
        self.handle_proxy_request(req)
    }

    fn handle_proxy_request(
        &self,
        req: nacho_contracts::http::HttpRequest,
    ) -> Result<Value, HostError> {
        if req.url.ends_with("/cancel") || req.url.ends_with("/steer") {
            *self.last_control.lock().unwrap() = Some(req.clone());
        }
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
            (services::SESSION, "append_event") => {
                self.appended.lock().unwrap().push(input);
                Ok(Value::Null)
            }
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

    fn emit<'a>(&'a self, topic: &'a str, data: Value) -> HostFuture<'a, Result<(), HostError>> {
        self.emitted_data
            .lock()
            .unwrap()
            .push((topic.to_owned(), data));
        self.emitted.lock().unwrap().push(topic.to_owned());
        Box::pin(async { Ok(()) })
    }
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

fn setup_configured_host(harness: AcpHarnessProfile) -> FakeHost {
    let host = FakeHost::default();
    block_on(api::dispatch(
        &host,
        services::ACP_REMOTE,
        "register_harness",
        encode(&RegisterAcpHarnessReq { harness }).unwrap(),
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
            service_tier: None,
            permission_mode: None,
        },
    }
}

fn setup_ephemeral_host() -> FakeHost {
    use nacho_contracts::acp_remote::{
        AcpHostDescriptor, AcpHostKind, AcpHostReadiness, RegisterAcpHostReq,
    };

    let host = setup_configured_host(sample_harness());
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
fn warm_sync_refreshes_audio_for_an_existing_model() -> Result<(), HostError> {
    use nacho_contracts::acp_remote::{
        AcpAuthState, AcpAuthStatus, AcpDiscoveredCatalog, AcpModelDiscovery,
    };
    use serde_json::json;

    let mut harness = sample_harness();
    harness.auth = Some(Default::default());
    harness.protocol = AcpProtocol::JsonRpcThreadStream;
    harness.launch.model_discovery = AcpModelDiscovery::JsonRpcModelList { args: Vec::new() };
    let host = setup_configured_host(harness);
    let status = AcpAuthStatus {
        harness_id: "demo-cli".into(),
        host_id: "http".into(),
        state: AcpAuthState::SignedIn,
        ..Default::default()
    };
    let mut catalog: AcpDiscoveredCatalog = crate::host::decode(json!({
        "models": [{"id":"same-id", "label":"Same model"}]
    }))?;
    block_on(crate::auth::save_cached_status(&host, &status))?;
    block_on(crate::models::save_cached_catalog(
        &host, "http", "demo-cli", &catalog,
    ))?;

    catalog.models[0].supports_audio = true;
    let response = |body: Value| {
        Some(HttpResponse {
            status: 200,
            headers: BTreeMap::new(),
            body: body.to_string(),
        })
    };
    *host.auth_response.lock().unwrap() = response(encode(&status)?);
    *host.models_response.lock().unwrap() = response(encode(&catalog)?);
    block_on(crate::sync::handle_auto_check_event(&host, json!({})))?;

    let presets = host.registered_presets.lock().unwrap();
    assert!(presets["acp_demo-cli"].model_audio["same-id"]);
    let cached = block_on(crate::models::load_cached_catalog(
        &host, "http", "demo-cli",
    ));
    assert_eq!(cached, Some(catalog));
    Ok(())
}

mod complete;
mod agent_only;
mod events;
mod ownership;
mod controls;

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
fn boundary_invalidates_pre_compaction_usage_but_never_finishes_the_turn() {
    let host = FakeHost::default();
    let ctx = crate::stream::SseContext {
        session_id: "session",
        turn_id: 1,
        host_id: "h",
        harness_id: "a",
        harness_label: "Agent",
        model: "m",
        resumed: None,
    };
    let prefix = concat!(
        "data: {\"type\":\"usage\",\"context_used\":900,\"context_window\":1000}\n",
        "data: {\"type\":\"compacted\"}\n",
    );
    assert!(block_on(crate::stream::parse_and_emit_sse(&host, &ctx, prefix)).is_err());
    for (usage, expected) in [
        ("", None),
        ("data: {\"type\":\"usage\",\"context_used\":100}\n", Some(100)),
    ] {
        let body = format!("{prefix}{usage}data: {{\"type\":\"done\",\"answer\":\"continued\"}}\n");
        let result = block_on(crate::stream::parse_and_emit_sse(&host, &ctx, &body)).unwrap();
        assert_eq!(result.answer, "continued");
        assert_eq!(result.prompt_tokens, expected);
        assert_eq!(result.context_window, Some(1000));
    }
}

#[test]
fn proxy_only_receives_speed_from_the_selected_models_catalog() -> Result<(), HostError> {
    let catalog = crate::host::decode(serde_json::json!({
        "models": [{"id":"selected","label":"Selected","service_tiers":[
            {"id":"priority","label":"Fast"}
        ]}]
    }))?;
    for (model, expected) in [("selected", Some("priority")), ("other", None)] {
        let host = setup_configured_host(sample_harness());
        block_on(crate::models::save_cached_catalog(
            &host, "http", "demo-cli", &catalog,
        ))?;
        let mut req = sample_turn();
        req.model_config.provider = "acp:demo-cli".into();
        req.model_config.model = model.into();
        req.model_config.service_tier = Some("priority".into());
        block_on(api::dispatch(
            &host,
            services::ACP_REMOTE,
            "run_external_turn",
            encode(&req)?,
        ))?;
        let turn = host.last_proxy_req.lock().unwrap().take().unwrap();
        assert_eq!(turn.service_tier.as_deref(), expected);
    }
    Ok(())
}

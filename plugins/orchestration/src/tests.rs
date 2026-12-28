#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use nacho_contracts::agent::{LoopPhase, RunTurnReq, TurnRes};
use nacho_contracts::llm::{ModelConfig, PermissionMode, ReasoningEffort};
use nacho_contracts::orchestration::{
    DelegateTaskReq, LaunchThreadReq, ReadThreadReq, SendThreadReq, TaskRole,
    ThreadSendMode, WaitThreadReq, WorkspaceIsolation,
};
use nacho_contracts::providers::{
    KeySource, ProviderPreset, ProviderStateRes, ResolveModelReq, ResolveModelRes,
};
use nacho_contracts::runtime::{
    GetThreadRuntimeReq, ListRuntimesRes, RuntimeReadiness, RuntimeTarget, SetThreadRuntimeReq,
    ThreadRuntimeRes,
};
use nacho_contracts::services;
use nacho_contracts::session::{
    AppendEventReq, CreateChildSessionReq, CreateSessionReq, GetEventsQuery, GetEventsRes,
    GetSessionReq, GetSessionRes, ListSessionsRes, SessionEvent, SessionKind, SessionMeta,
};
use nacho_contracts::storage::{
    KvComparePutReq, KvDeleteReq, KvEntry, KvGetReq, KvGetRes, KvListReq, KvListRes, KvPutReq,
};
use nacho_contracts::tools::TurnStatusRes;
use serde_json::{Value, json};

use crate::api;
use crate::host::{Host, HostError, HostFuture};

mod delegation;
mod history;
mod transfer;
mod mailbox;
mod wave1;

#[derive(Default)]
struct FakeHost {
    cloud: bool,
    sandbox_calls: Mutex<Vec<(String, Value)>>,
    kv: Mutex<BTreeMap<(String, String), Value>>,
    sessions: Mutex<BTreeMap<String, SessionMeta>>,
    events: Mutex<BTreeMap<String, Vec<SessionEvent>>>,
    checkpoints: Mutex<BTreeMap<String, Value>>,
    providers_unready: Mutex<bool>,
    registered_tools: Mutex<Vec<String>>,
    cancelled: Mutex<Vec<String>>,
    running_sessions: Mutex<Vec<String>>,
    remote_running: Mutex<Option<Vec<String>>>,
    remote_cancelled: Mutex<Vec<String>>,
    provider_state: Mutex<Option<ProviderStateRes>>,
    runtimes: Mutex<Option<ListRuntimesRes>>,
    thread_runtimes: Mutex<BTreeMap<String, String>>,
    fail_sessions: Mutex<BTreeSet<String>>,
    provider_fail_sessions: Mutex<BTreeSet<String>>,
    pending_sessions: Mutex<BTreeSet<String>>,
    emitted: Mutex<Vec<(String, Value)>>,
    timers: Mutex<Vec<Value>>,
    resumes: Mutex<Vec<String>>,
    run_turns: Mutex<Vec<RunTurnReq>>,
    local_turns: Mutex<Vec<RunTurnReq>>,
    use_local_turn: Mutex<bool>,
    get_events_requests: Mutex<Vec<Value>>,
    event_page_cap: Option<usize>,
    resolve_requests: Mutex<Vec<Value>>,
    spawn_enabled: Mutex<bool>,
    reject_spawn: Mutex<bool>,
    spawn_calls: Mutex<Vec<(String, String, Value)>>,
}

impl FakeHost {
    fn with_executor() -> Self {
        Self {
            spawn_enabled: Mutex::new(true),
            ..Self::default()
        }
    }

    fn handle_storage(&self, method: &str, input: Value) -> Result<Value, HostError> {
        match method {
            "kv_get" => {
                let req: KvGetReq = serde_json::from_value(input).unwrap();
                let value = self.kv.lock().unwrap().get(&(req.namespace, req.key)).cloned();
                Ok(serde_json::to_value(KvGetRes { value }).unwrap())
            }
            "kv_put" => {
                let req: KvPutReq = serde_json::from_value(input).unwrap();
                self.kv
                    .lock()
                    .unwrap()
                    .insert((req.namespace, req.key), req.value);
                Ok(Value::Null)
            }
            "kv_compare_put" => {
                let req: KvComparePutReq = serde_json::from_value(input).unwrap();
                let key = (req.write.namespace, req.write.key);
                let mut kv = self.kv.lock().unwrap();
                let current = kv.get(&key).cloned();
                if current != req.expected {
                    return Ok(Value::Bool(false));
                }
                kv.insert(key, req.write.value);
                Ok(Value::Bool(true))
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
                    .filter(|((ns, key), _)| ns == &req.namespace && key.starts_with(&req.prefix))
                    .map(|((_, key), value)| KvEntry {
                        key: key.clone(),
                        value: value.clone(),
                    })
                    .collect();
                Ok(serde_json::to_value(KvListRes { entries }).unwrap())
            }
            _ => Err(HostError::new("unknown_method", method)),
        }
    }

    fn handle_providers(&self, method: &str, input: Value) -> Result<Value, HostError> {
        match method {
            "get_state" => {
                let state = self.provider_state.lock().unwrap().clone();
                match state {
                    Some(state) => Ok(serde_json::to_value(state).unwrap()),
                    None => Err(HostError::new("service_not_found", "providers unavailable")),
                }
            }
            "resolve_model" => self.handle_resolve_model(input),
            _ => Err(HostError::new("service_not_found", "providers unavailable")),
        }
    }

    fn handle_resolve_model(&self, input: Value) -> Result<Value, HostError> {
        self.resolve_requests.lock().unwrap().push(input.clone());
        if *self.providers_unready.lock().unwrap() {
            return Ok(json!({
                "config": { "provider": "", "model": "" },
                "provider_label": "",
                "ready": false
            }));
        }
        let Some(state) = self.provider_state.lock().unwrap().clone() else {
            return Err(HostError::new("service_not_found", "providers unavailable"));
        };
        let req: ResolveModelReq = serde_json::from_value(input).unwrap_or_default();
        let provider_id = req.provider_id.unwrap_or_else(|| state.active_provider_id.clone());
        let Some(preset) = state.providers.iter().find(|preset| preset.id == provider_id) else {
            return Ok(serde_json::to_value(unready_resolve("", None, None)).unwrap());
        };
        let model = req
            .model
            .or_else(|| {
                (preset.id == state.active_provider_id && !state.active_model.is_empty())
                    .then(|| state.active_model.clone())
            })
            .or_else(|| preset.models.first().cloned())
            .unwrap_or_default();
        let reasoning = resolve_reasoning(preset, &model, req.reasoning_effort);
        let perm = resolve_permission(
            preset,
            req.permission_mode.unwrap_or(state.active_permission_mode),
        );
        let base_url = preset
            .base_url_override
            .clone()
            .filter(|url| !url.trim().is_empty())
            .unwrap_or_else(|| preset.default_base_url.clone());
        let ready = preset.key_source != KeySource::Missing && !model.is_empty();
        let config = ModelConfig {
            provider: if ready {
                preset.protocol.clone()
            } else {
                String::new()
            },
            model: if ready { model } else { String::new() },
            base_url: Some(base_url),
            api_key: None,
            max_tokens: None,
            reasoning_effort: reasoning,
            reasoning_effort_value: None,
            service_tier: None,
            permission_mode: Some(perm),
            account_id: req.account_id,
        };
        Ok(serde_json::to_value(ResolveModelRes {
            config,
            provider_label: preset.label.clone(),
            supports_audio: Some(false),
            supports_vision: false,
            context_window: None,
            ready,
        })
        .unwrap())
    }

    fn handle_runtimes(&self, method: &str, input: Value) -> Result<Value, HostError> {
        let runtimes = self.runtimes.lock().unwrap().clone();
        match method {
            "list" => match runtimes {
                Some(res) => Ok(serde_json::to_value(res).unwrap()),
                None => Err(HostError::new("service_not_found", "runtimes unavailable")),
            },
            "get_thread_runtime" => {
                let Some(res) = runtimes else {
                    return Err(HostError::new("service_not_found", "runtimes unavailable"));
                };
                let req: GetThreadRuntimeReq = serde_json::from_value(input).unwrap();
                let runtime_id = self
                    .thread_runtimes
                    .lock()
                    .unwrap()
                    .get(&req.session_id)
                    .cloned()
                    .unwrap_or_else(|| res.default_runtime_id.clone());
                Ok(serde_json::to_value(ThreadRuntimeRes {
                    session_id: req.session_id,
                    runtime_id,
                })
                .unwrap())
            }
            "set_thread_runtime" => {
                if runtimes.is_none() {
                    return Err(HostError::new("service_not_found", "runtimes unavailable"));
                }
                let req: SetThreadRuntimeReq = serde_json::from_value(input).unwrap();
                self.thread_runtimes
                    .lock()
                    .unwrap()
                    .insert(req.session_id, req.runtime_id);
                Ok(Value::Null)
            }
            _ => Err(HostError::new("service_not_found", "runtimes unavailable")),
        }
    }

    fn handle_session(&self, method: &str, input: Value) -> Result<Value, HostError> {
        match method {
            "create_session" => {
                let req: CreateSessionReq = serde_json::from_value(input).unwrap();
                Ok(self.insert_session(SessionMeta {
                    id: req.id,
                    title: req.title,
                    title_source: Default::default(),
                    parent_session_id: None,
                    forked_from_seq: None,
                    kind: SessionKind::Thread,
                    archived: false,
                    created_at_ms: 0,
                    updated_at_ms: 0,
                }))
            }
            "create_child_session" => {
                let req: CreateChildSessionReq = serde_json::from_value(input).unwrap();
                Ok(self.insert_session(SessionMeta {
                    id: req.id,
                    title: req.title,
                    title_source: Default::default(),
                    parent_session_id: Some(req.parent_session_id),
                    forked_from_seq: None,
                    kind: SessionKind::Subagent,
                    archived: false,
                    created_at_ms: 0,
                    updated_at_ms: 0,
                }))
            }
            "get_session" => {
                let req: GetSessionReq = serde_json::from_value(input).unwrap();
                let session = self.sessions.lock().unwrap().get(&req.id).cloned();
                Ok(serde_json::to_value(GetSessionRes { session }).unwrap())
            }
            "list_sessions" => {
                let sessions = self.sessions.lock().unwrap().values().cloned().collect();
                Ok(serde_json::to_value(ListSessionsRes { sessions }).unwrap())
            }
            "get_events" => Ok(self.get_events(input)),
            "get_checkpoint" => {
                let sid = input["session_id"].as_str().unwrap_or_default();
                let checkpoint = self.checkpoints.lock().unwrap().get(sid).cloned();
                Ok(json!({ "checkpoint": checkpoint }))
            }
            "append_event" => Ok(self.append_event(input)),
            _ => Err(HostError::new("unknown_method", method)),
        }
    }

    fn get_events(&self, input: Value) -> Value {
        self.get_events_requests.lock().unwrap().push(input.clone());
        let query: GetEventsQuery = serde_json::from_value(input).unwrap();
        let req = query.req;
        let mut events = self
            .events
            .lock()
            .unwrap()
            .get(&req.session_id)
            .cloned()
            .unwrap_or_default();
        events.retain(|e| {
            e.seq > req.after_seq && query.before_seq.is_none_or(|n| e.seq < n)
        });
        let limit = req.limit.unwrap().min(self.event_page_cap.unwrap_or(usize::MAX));
        if query.before_seq.is_some() {
            events.drain(..events.len().saturating_sub(limit));
        } else {
            events.truncate(limit);
        }
        serde_json::to_value(GetEventsRes { events }).unwrap()
    }

    fn insert_session(&self, meta: SessionMeta) -> Value {
        self.sessions
            .lock()
            .unwrap()
            .insert(meta.id.clone(), meta.clone());
        serde_json::to_value(meta).unwrap()
    }

    fn append_event(&self, input: Value) -> Value {
        let req: AppendEventReq = serde_json::from_value(input).unwrap();
        let mut map = self.events.lock().unwrap();
        let list = map.entry(req.session_id.clone()).or_default();
        let seq = list.len() as u64 + 1;
        let event = SessionEvent {
            seq,
            session_id: req.session_id,
            kind: req.kind,
            payload: req.payload,
        };
        list.push(event.clone());
        serde_json::to_value(event).unwrap()
    }

    fn handle_remote(&self, method: &str, input: &Value) -> Result<Value, HostError> {
        let sid = input["session_id"].as_str().unwrap_or_default().to_owned();
        match method {
            "turn_status" => {
                let running = self
                    .remote_running
                    .lock()
                    .unwrap()
                    .as_ref()
                    .is_some_and(|sessions| sessions.contains(&sid));
                Ok(json!({ "session_id": sid, "running": running, "step": 0 }))
            }
            "cancel_turn" => {
                self.remote_cancelled.lock().unwrap().push(sid);
                Ok(Value::Null)
            }
            _ => Err(HostError::new("unknown_method", method)),
        }
    }

    fn pending_turn(&self, session_id: &str) -> Option<Value> {
        if !self.pending_sessions.lock().unwrap().contains(session_id) {
            return None;
        }
        let res = TurnRes {
            stop: None,
            session_id: session_id.to_owned(),
            turn_id: 1,
            step: 1,
            steps_executed: 1,
            phase: LoopPhase::PendingApproval {
                call_id: "call-child".to_owned(),
                request_id: "req-child".to_owned(),
            },
        };
        serde_json::to_value(res).ok()
    }

    fn turn_failure(&self, session_id: &str) -> Option<HostError> {
        if self.fail_sessions.lock().unwrap().contains(session_id) {
            return Some(HostError::new(
                "turn_busy",
                "Another turn is already running on this thread.",
            ));
        }
        if self
            .provider_fail_sessions
            .lock()
            .unwrap()
            .contains(session_id)
        {
            return Some(HostError::new(
                "provider_error",
                "Provider request failed.",
            ));
        }
        None
    }

    fn next_turn_id(&self, id: &str, seq: u64) -> u64 {
        self.checkpoints
            .lock()
            .unwrap()
            .get(id)
            .and_then(|cp| cp["turn_id"].as_u64())
            .map_or(seq, |id| id + 1)
    }

    fn handle_loop(&self, method: &str, input: Value) -> Result<Value, HostError> {
        match method {
            "resume" => {
                let id = input["session_id"].as_str().unwrap();
                self.resumes.lock().unwrap().push(id.to_owned());
                Ok(
                    json!({"session_id":id,"turn_id":1,"step":2,"steps_executed":1,"phase":{"phase":"completed","answer":"Resumed"}}),
                )
            }
            "run_turn" => {
                let req: RunTurnReq = serde_json::from_value(input).unwrap();
                self.run_turns.lock().unwrap().push(req.clone());
                if let Some(error) = self.turn_failure(&req.session_id) {
                    return Err(error);
                }
                if let Some(res) = self.pending_turn(&req.session_id) {
                    return Ok(res);
                }
                let answer = format!("Handled: {}", req.prompt.lines().last().unwrap_or(""));
                let mut map = self.events.lock().unwrap();
                let list = map.entry(req.session_id.clone()).or_default();
                let seq = list.len() as u64 + 1;
                list.push(SessionEvent {
                    seq,
                    session_id: req.session_id.clone(),
                    kind: "assistant_message".to_owned(),
                    payload: json!({ "role": "assistant", "content": &answer }),
                });
                let res = TurnRes {
                    stop: None,
                    session_id: req.session_id.clone(),
                    turn_id: self.next_turn_id(&req.session_id, seq),
                    step: 1,
                    steps_executed: 1,
                    phase: LoopPhase::Completed { answer },
                };
                Ok(serde_json::to_value(res).unwrap())
            }
            "turn_status" => {
                let session_id = input["session_id"].as_str().unwrap_or_default().to_owned();
                let running = self.running_sessions.lock().unwrap().contains(&session_id);
                Ok(serde_json::to_value(TurnStatusRes {
                    session_id,
                    running,
                    step: 0,
                    detail: None,
                })
                .unwrap())
            }
            "cancel_turn" => {
                if let Some(id) = input["session_id"].as_str() {
                    self.cancelled.lock().unwrap().push(id.to_owned());
                }
                Ok(Value::Null)
            }
            _ => Err(HostError::new("unknown_method", method)),
        }
    }
}

impl Host for FakeHost {
    fn has_peer_threads(&self) -> bool {
        self.cloud
    }

    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        let out = match service {
            services::EXEC if method == "transfer_thread_file" && self.cloud => Ok(json!(42)),
            _ if matches!(
                (service, method),
                (services::EXEC, "bootstrap_sandbox_workspace")
                    | (services::SANDBOXES, "sleep_compute")
            ) =>
            {
                self.sandbox_calls
                    .lock()
                    .unwrap()
                    .push((method.into(), input));
                Ok(Value::Null)
            }
            services::TIMER if method == "schedule" => {
                self.timers.lock().unwrap().push(input);
                Ok(Value::Null)
            }
            services::STORAGE => self.handle_storage(method, input),
            services::SESSION => self.handle_session(method, input),
            services::LOOP if method == "run_turn" => {
                let response = self.handle_loop(method, input);
                return Box::pin(async move {
                    tokio::task::yield_now().await;
                    response
                });
            }
            services::LOOP => self.handle_loop(method, input),
            services::PROVIDERS => self.handle_providers(method, input),
            services::RUNTIMES
                if matches!(method, "list" | "get_thread_runtime" | "set_thread_runtime") =>
            {
                self.handle_runtimes(method, input)
            }
            services::RUNTIMES if self.remote_running.lock().unwrap().is_some() => {
                self.handle_remote(method, &input)
            }
            services::TOOLS if method == "register_tool" => {
                if let Some(name) = input["def"]["name"].as_str() {
                    self.registered_tools.lock().unwrap().push(name.to_owned());
                }
                Ok(Value::Null)
            }
            services::TOOLS if method == "unregister_plugin" => {
                self.registered_tools.lock().unwrap().clear();
                Ok(Value::Null)
            }
            _ => Err(HostError::new("service_not_found", format!("not found: {service}"))),
        };
        Box::pin(async move { out })
    }

    fn emit<'a>(&'a self, topic: &'a str, data: Value) -> HostFuture<'a, Result<(), HostError>> {
        self.emitted
            .lock()
            .unwrap()
            .push((topic.to_owned(), data));
        Box::pin(async { Ok(()) })
    }

    fn has_scheduled_turn(&self, id: &str) -> bool {
        self.spawn_calls.lock().unwrap().iter().any(|(_, method, input)| {
            method == "_execute_thread_turn" && input["thread_id"] == id
        })
    }

    fn can_spawn(&self) -> bool {
        *self.spawn_enabled.lock().unwrap()
    }

    fn spawn_call(&self, service: String, method: String, input: Value) -> bool {
        if !self.can_spawn() || *self.reject_spawn.lock().unwrap() {
            return false;
        }
        self.spawn_calls
            .lock()
            .unwrap()
            .push((service, method, input));
        true
    }

    fn run_local_turn<'a>(
        &'a self,
        request: RunTurnReq,
    ) -> Option<HostFuture<'a, Result<TurnRes, HostError>>> {
        if !*self.use_local_turn.lock().unwrap() {
            return None;
        }
        self.local_turns.lock().unwrap().push(request.clone());
        let input = serde_json::to_value(request).unwrap();
        let out = self.handle_loop("run_turn", input).map(|val| {
            serde_json::from_value::<TurnRes>(val).unwrap()
        });
        Some(Box::pin(async move { out }))
    }
}

fn resolve_reasoning(
    preset: &ProviderPreset,
    model: &str,
    requested: Option<ReasoningEffort>,
) -> Option<ReasoningEffort> {
    let levels = preset
        .model_reasoning_levels
        .get(model)
        .cloned()
        .unwrap_or_default();
    requested.and_then(|effort| {
        if levels.contains(&effort) {
            Some(effort)
        } else if effort == ReasoningEffort::Extra && levels.contains(&ReasoningEffort::High) {
            Some(ReasoningEffort::High)
        } else {
            None
        }
    })
}

fn resolve_permission(preset: &ProviderPreset, requested: PermissionMode) -> PermissionMode {
    let allowed = if preset.supported_permission_modes.is_empty() {
        PermissionMode::ALL.to_vec()
    } else {
        preset.supported_permission_modes.clone()
    };
    if allowed.contains(&requested) {
        requested
    } else {
        allowed.first().copied().unwrap_or(PermissionMode::Supervised)
    }
}

fn unready_resolve(
    model: &str,
    reasoning_effort: Option<ReasoningEffort>,
    permission_mode: Option<PermissionMode>,
) -> ResolveModelRes {
    ResolveModelRes {
        config: ModelConfig {
            provider: String::new(),
            model: model.to_owned(),
            base_url: None,
            api_key: None,
            max_tokens: None,
            reasoning_effort,
            reasoning_effort_value: None,
            service_tier: None,
            permission_mode,
            account_id: None,
        },
        provider_label: String::new(),
        supports_audio: Some(false),
        supports_vision: false,
        context_window: None,
        ready: false,
    }
}

fn provider_preset(
    id: &str,
    protocol: &str,
    base_url: &str,
    models: &[&str],
) -> ProviderPreset {
    let mut model_reasoning_levels = BTreeMap::new();
    let mut model_labels = BTreeMap::new();
    for model in models {
        model_labels.insert((*model).to_owned(), (*model).to_owned());
        model_reasoning_levels.insert(
            (*model).to_owned(),
            vec![
                ReasoningEffort::Low,
                ReasoningEffort::Medium,
                ReasoningEffort::High,
            ],
        );
    }
    ProviderPreset {
        id: id.to_owned(),
        plugin_id: "test".to_owned(),
        service: "test".to_owned(),
        label: id.to_owned(),
        icon: None,
        protocol: protocol.to_owned(),
        default_base_url: base_url.to_owned(),
        requires_key: false,
        env_var: None,
        models: models.iter().map(|model| (*model).to_owned()).collect(),
        fast_models: Vec::new(),
        fast_text_ready: false,
        model_labels,
        key_source: KeySource::NotRequired,
        base_url_override: None,
        masked_key: None,
        model_reasoning_levels,
        model_reasoning_options: Default::default(),
        model_service_tiers: Default::default(),
        model_audio: Default::default(),
        model_vision: BTreeMap::new(),
        supported_permission_modes: Vec::new(),
    }
}

fn runtime_target(id: &str) -> RuntimeTarget {
    RuntimeTarget {
        id: id.to_owned(),
        plugin_id: "test".to_owned(),
        service: "test".to_owned(),
        label: id.to_owned(),
        icon: String::new(),
        description: String::new(),
        connection_id: None,
        priority: 0,
        enabled: true,
        readiness: RuntimeReadiness::Ready,
        status_detail: None,
        connect_action: None,
        connect_label: None,
        disconnect_action: None,
        deploy_plan: None,
        inventory: None,
        capabilities: Vec::new(),
    }
}

fn run<F: std::future::Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(future)
}

fn call_orch<H: Host, T: serde::de::DeserializeOwned>(host: &H, method: &str, body: Value) -> T {
    let out = run(api::dispatch(host, services::ORCHESTRATION, method, body)).unwrap();
    serde_json::from_value(out).unwrap()
}

fn invoke(host: &FakeHost, id: &str, tool: &str, arguments: Value) -> Value {
    let out: Value = call_orch(
        host,
        "invoke_tool",
        json!({
            "session_id": id, "tool_name": tool, "arguments": arguments,
        }),
    );
    assert_eq!(out["ok"], true);
    serde_json::from_str(out["output"].as_str().unwrap()).unwrap()
}

fn flush(host: &FakeHost) {
    let calls = std::mem::take(&mut *host.spawn_calls.lock().unwrap());
    assert!(!calls.is_empty());
    for (_, method, input) in calls {
        let _: Value = call_orch(host, &method, input);
    }
    let mut calls = host.spawn_calls.lock().unwrap();
    let (wakes, remaining): (Vec<_>, Vec<_>) = std::mem::take(&mut *calls)
        .into_iter()
        .partition(|(_, method, _)| method == "_wake_parent");
    *calls = remaining;
    drop(calls);
    for (_, method, input) in wakes {
        let _: Value = call_orch(host, &method, input);
    }
}

#[test]
fn top_level_thread_launch_send_read_and_wait_work_end_to_end() {
    let host = FakeHost::with_executor();
    let launched: nacho_contracts::orchestration::LaunchThreadRes = call_orch(
        &host,
        "launch_thread",
        serde_json::to_value(LaunchThreadReq {
            title: "Refactor auth".to_owned(),
            caller_session_id: None,
            message: Some("Start plan".to_owned()),
            provider_id: None,
            model: None,
            reasoning_effort: None,
            permission_mode: None,
            runtime_id: None,
            project_id: None,
        })
        .unwrap(),
    );
    assert!(launched.started && launched.summary.is_none());
    assert!(host.run_turns.lock().unwrap().is_empty());
    flush(&host);
    let sent: nacho_contracts::orchestration::SendThreadRes = call_orch(
        &host,
        "send_to_thread",
        serde_json::to_value(SendThreadReq {
            automation: None,
            thread_id: launched.session.id.clone(),
            message: "Proceed to step 2".to_owned(),
            mode: ThreadSendMode::Auto,
        })
        .unwrap(),
    );
    assert!(sent.dispatched && sent.summary.is_none());
    assert_eq!(host.run_turns.lock().unwrap().len(), 1);
    flush(&host);
    let read: nacho_contracts::orchestration::ReadThreadRes = call_orch(
        &host,
        "read_thread",
        serde_json::to_value(ReadThreadReq {
            thread_id: launched.session.id.clone(),
            after_seq: Some(0),
            limit: Some(10),
            ..Default::default()
        })
        .unwrap(),
    );
    assert_eq!(read.events.len(), 2);
    let waited: nacho_contracts::orchestration::WaitThreadRes = call_orch(
        &host,
        "wait_thread",
        serde_json::to_value(WaitThreadReq {
            thread_id: launched.session.id,
            until_delegated_work_settled: true,
            timeout_ms: Some(100),
            ..Default::default()
        })
        .unwrap(),
    );
    assert!(waited.settled);
    assert!(waited.summary.unwrap().contains("Proceed to step 2"));
    assert!(host.run_turns.lock().unwrap().iter().all(|turn| turn.agent.is_none()));
}

fn archive_error(host: &impl Host, id: &str) -> String {
    run(api::dispatch(
        host,
        services::ORCHESTRATION,
        "set_thread_archived",
        json!({ "thread_id": id, "archived": true }),
    ))
    .unwrap_err()
    .code
}

#[test]
fn archive_rejects_missing_child_and_busy_threads_without_cancelling() {
    let host = FakeHost::default();
    host.handle_session("create_session", json!({"id":"helper"})).unwrap();
    host.handle_session(
        "create_child_session",
        json!({"id":"child","parent_session_id":"helper"}),
    )
    .unwrap();
    assert_eq!(archive_error(&host, ""), "invalid_request");
    assert_eq!(archive_error(&host, "help"), "thread_not_found");
    assert_eq!(archive_error(&host, "child"), "invalid_request");
    host.running_sessions.lock().unwrap().push("helper".into());
    assert_eq!(archive_error(&host, "helper"), "turn_busy");
    assert!(!host.sessions.lock().unwrap()["helper"].archived);
    assert!(host.cancelled.lock().unwrap().is_empty());
    assert!(host.emitted.lock().unwrap().is_empty());
}

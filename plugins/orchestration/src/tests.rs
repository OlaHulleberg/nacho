#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use nacho_contracts::agent::{LoopPhase, RunTurnReq, TurnRes};
use nacho_contracts::llm::{ModelConfig, PermissionMode, ReasoningEffort};
use nacho_contracts::orchestration::{
    DelegateTaskReq, LaunchThreadReq, ReadThreadReq, SendThreadReq, SetThreadArchivedReq,
    SetThreadArchivedRes, TaskCancelReq, TaskMode, TaskRole, TaskStatusReq, ThreadSendMode,
    WaitThreadReq, WorkState, WorkspaceIsolation,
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
    AppendEventReq, CreateChildSessionReq, CreateSessionReq, GetEventsReq, GetEventsRes,
    GetSessionReq, GetSessionRes, ListSessionsRes, SessionEvent, SessionKind, SessionMeta,
};
use nacho_contracts::storage::{
    KvComparePutReq, KvDeleteReq, KvEntry, KvGetReq, KvGetRes, KvListReq, KvListRes, KvPutReq,
};
use nacho_contracts::tools::{InvokeToolReq, TurnStatusRes};
use serde_json::{Value, json};

use crate::api;
use crate::host::{Host, HostError, HostFuture};

mod empty_response;
mod executor;
mod remote;
mod wave1;

#[derive(Default)]
struct FakeHost {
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
    run_turns: Mutex<Vec<RunTurnReq>>,
    resolve_requests: Mutex<Vec<Value>>,
    spawn_enabled: Mutex<bool>,
    spawn_calls: Mutex<Vec<(String, String, Value)>>,
}

impl FakeHost {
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
            "get_events" => {
                let req: GetEventsReq = serde_json::from_value(input).unwrap();
                let events = self
                    .events
                    .lock()
                    .unwrap()
                    .get(&req.session_id)
                    .cloned()
                    .unwrap_or_default();
                Ok(serde_json::to_value(GetEventsRes { events }).unwrap())
            }
            "get_checkpoint" => {
                let sid = input["session_id"].as_str().unwrap_or_default();
                let checkpoint = self.checkpoints.lock().unwrap().get(sid).cloned();
                Ok(json!({ "checkpoint": checkpoint }))
            }
            "append_event" => Ok(self.append_event(input)),
            _ => Err(HostError::new("unknown_method", method)),
        }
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

    fn handle_loop(&self, method: &str, input: Value) -> Result<Value, HostError> {
        match method {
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
                    session_id: req.session_id,
                    turn_id: 1,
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
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        let out = match service {
            services::STORAGE => self.handle_storage(method, input),
            services::SESSION => self.handle_session(method, input),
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

    fn can_spawn(&self) -> bool {
        *self.spawn_enabled.lock().unwrap()
    }

    fn spawn_call(&self, service: String, method: String, input: Value) -> bool {
        if !self.can_spawn() {
            return false;
        }
        self.spawn_calls
            .lock()
            .unwrap()
            .push((service, method, input));
        true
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

#[test]
fn mount_registers_orchestration_tools_and_unmount_clears_them() {
    let host = FakeHost::default();
    run(api::mount(&host)).unwrap();
    let tools = host.registered_tools.lock().unwrap().clone();
    assert_eq!(tools.len(), 10);
    assert!(tools.contains(&"set_thread_archived".to_owned()));
    assert!(tools.contains(&"orchestrator_capabilities".to_owned()));
    assert!(tools.contains(&"delegate_task".to_owned()));
    assert!(tools.contains(&"launch_thread".to_owned()));
    assert!(tools.contains(&"send_to_thread".to_owned()));
    run(api::unmount(&host)).unwrap();
    assert!(host.registered_tools.lock().unwrap().is_empty());
}

#[test]
fn delegate_task_creates_child_session_and_returns_summary() {
    let host = FakeHost::default();
    let req = DelegateTaskReq {
        parent_session_id: "root-1".to_owned(),
        task: "Audit crate dependencies".to_owned(),
        title: Some("Dep audit".to_owned()),
        role: TaskRole::Review,
        mode: TaskMode::Wait,
        isolation: WorkspaceIsolation::Shared,
        provider_id: None,
        model: None,
        reasoning_effort: None,
        permission_mode: None,
        runtime_id: None,
    };
    let out = run(api::dispatch(
        &host,
        services::ORCHESTRATION,
        "delegate_task",
        serde_json::to_value(req).unwrap(),
    ))
    .unwrap();
    let res: nacho_contracts::orchestration::DelegateTaskRes = serde_json::from_value(out).unwrap();
    assert_eq!(res.task.work_state, WorkState::ResultAvailable);
    assert_eq!(res.task.depth, 1);
    assert!(res.task.summary.unwrap().contains("Audit crate dependencies"));
    let child = host
        .sessions
        .lock()
        .unwrap()
        .get(&res.task.child_session_id)
        .cloned()
        .unwrap();
    assert_eq!(child.parent_session_id.as_deref(), Some("root-1"));
}

fn sample_task(
    task_id: &str,
    parent_session_id: &str,
    child_session_id: &str,
    depth: u32,
) -> nacho_contracts::orchestration::DelegatedTask {
    nacho_contracts::orchestration::DelegatedTask {
        task_id: task_id.to_owned(),
        parent_session_id: parent_session_id.to_owned(),
        child_session_id: child_session_id.to_owned(),
        title: task_id.to_owned(),
        role: TaskRole::Implementation,
        task: "Do work".to_owned(),
        depth,
        work_state: WorkState::Working,
        summary: None,
        error: None,
        provider_id: None,
        model: None,
        reasoning_effort: None,
        permission_mode: None,
        runtime_id: None,
        isolation: WorkspaceIsolation::Shared,
        worktree_path: None,
        worktree_branch: None,
        delivered: false,
        started_at_ms: None,
        finished_at_ms: None,
        created_seq: u64::from(depth),
        updated_seq: u64::from(depth),
    }
}

fn call_orch<H: Host, T: serde::de::DeserializeOwned>(host: &H, method: &str, body: Value) -> T {
    let out = run(api::dispatch(host, services::ORCHESTRATION, method, body)).unwrap();
    serde_json::from_value(out).unwrap()
}

#[test]
fn recursive_cancel_stops_parent_and_descendant_tasks() {
    let host = FakeHost::default();
    run(crate::store::save_task(&host, &sample_task("task-1", "root", "sub-1", 1))).unwrap();
    run(crate::store::save_task(&host, &sample_task("task-2", "sub-1", "sub-2", 2))).unwrap();
    let cancelled: nacho_contracts::orchestration::TaskCancelRes = call_orch(
        &host,
        "task_cancel",
        serde_json::to_value(TaskCancelReq {
            task_id: "task-1".to_owned(),
            reason: Some("Stop".to_owned()),
        })
        .unwrap(),
    );
    assert_eq!(cancelled.task.work_state, WorkState::Cancelled);
    assert_eq!(cancelled.cancelled_descendants, 1);
    let child_status: nacho_contracts::orchestration::TaskStatusRes = call_orch(
        &host,
        "task_status",
        serde_json::to_value(TaskStatusReq {
            task_id: "task-2".to_owned(),
        })
        .unwrap(),
    );
    assert_eq!(child_status.task.work_state, WorkState::Cancelled);
}

#[test]
fn top_level_thread_launch_send_read_and_wait_work_end_to_end() {
    let host = FakeHost::default();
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
            mode: TaskMode::Wait,
        })
        .unwrap(),
    );
    assert!(launched.started);
    let sent: nacho_contracts::orchestration::SendThreadRes = call_orch(
        &host,
        "send_to_thread",
        serde_json::to_value(SendThreadReq {
            automation: None,
            thread_id: launched.session.id.clone(),
            message: "Proceed to step 2".to_owned(),
            mode: ThreadSendMode::Auto,
            wait: true,
        })
        .unwrap(),
    );
    assert!(sent.dispatched);
    let read: nacho_contracts::orchestration::ReadThreadRes = call_orch(
        &host,
        "read_thread",
        serde_json::to_value(ReadThreadReq {
            thread_id: launched.session.id.clone(),
            after_seq: 0,
            limit: Some(10),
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
        })
        .unwrap(),
    );
    assert!(waited.settled);
    assert!(waited.summary.unwrap().contains("Proceed to step 2"));
    assert!(host.run_turns.lock().unwrap().iter().all(|turn| turn.agent.is_none()));
}

#[test]
fn invoke_tool_routes_delegate_task_cleanly() {
    let host = FakeHost::default();
    let req = InvokeToolReq {
        session_id: "sess-a".to_owned(),
        tool_name: "delegate_task".to_owned(),
        arguments: json!({
            "task": "Write unit tests",
            "role": "test",
            "mode": "wait"
        }),

        invocation: None,
    };
    let out = run(api::dispatch(
        &host,
        services::ORCHESTRATION,
        "invoke_tool",
        serde_json::to_value(req).unwrap(),
    ))
    .unwrap();
    let res: nacho_contracts::tools::InvokeToolRes = serde_json::from_value(out).unwrap();
    assert!(res.ok);
    assert!(res.summary.contains("test"));
}

#[test]
fn unready_providers_inherits_caller_checkpoint_for_delegate_and_launch() {
    let host = FakeHost::default();
    *host.providers_unready.lock().unwrap() = true;
    let checkpoint = nacho_contracts::agent::LoopCheckpoint {
        session_id: "cf-parent".to_owned(),
        turn_id: 1,
        step: 1,
        max_steps: 32,
        phase: LoopPhase::PendingModel,
        model_config: nacho_contracts::llm::ModelConfig {
            provider: "anthropic".to_owned(),
            model: "claude-sonnet-4".to_owned(),
            base_url: None,
            api_key: Some("sk-remote".to_owned()),
            max_tokens: None,
            reasoning_effort: None,
            reasoning_effort_value: None,
            account_id: None,
            permission_mode: None,
        },
        messages: Vec::new(),
        drop_on_compaction_indices: Vec::new(),
        supports_audio: None,
        supports_vision: None,
        context_window: None,
        prompt_usage: None,
    };
    host.checkpoints
        .lock()
        .unwrap()
        .insert("cf-parent".to_owned(), serde_json::to_value(checkpoint).unwrap());
    let del: nacho_contracts::tools::InvokeToolRes = call_orch(
        &host,
        "invoke_tool",
        serde_json::to_value(InvokeToolReq {
            session_id: "cf-parent".to_owned(),
            tool_name: "delegate_task".to_owned(),
            arguments: json!({ "task": "Say hi", "mode": "wait" }),

        invocation: None,
    })
        .unwrap(),
    );
    assert!(del.ok);
    let launched: nacho_contracts::tools::InvokeToolRes = call_orch(
        &host,
        "invoke_tool",
        serde_json::to_value(InvokeToolReq {
            session_id: "cf-parent".to_owned(),
            tool_name: "launch_thread".to_owned(),
            arguments: json!({ "title": "Peer", "message": "Hi", "mode": "wait" }),

        invocation: None,
    })
        .unwrap(),
    );
    assert!(launched.ok);
}

#[test]
fn send_to_finished_subagent_refreshes_task_status_and_list_threads_hides_subagents_by_default() {
    let host = FakeHost::default();
    let del: nacho_contracts::orchestration::DelegateTaskRes = call_orch(
        &host,
        "delegate_task",
        serde_json::to_value(DelegateTaskReq {
            parent_session_id: "root-2".to_owned(),
            task: "Initial work".to_owned(),
            title: Some("Worker".to_owned()),
            role: TaskRole::Research,
            mode: TaskMode::Wait,
            isolation: WorkspaceIsolation::Shared,
            provider_id: None,
            model: None,
            reasoning_effort: None,
            permission_mode: None,
            runtime_id: None,
        })
        .unwrap(),
    );
    let _: nacho_contracts::orchestration::SendThreadRes = call_orch(
        &host,
        "send_to_thread",
        serde_json::to_value(SendThreadReq {
            automation: None,
            thread_id: del.task.child_session_id.clone(),
            message: "Follow-up summary".to_owned(),
            mode: ThreadSendMode::Auto,
            wait: true,
        })
        .unwrap(),
    );
    let status: nacho_contracts::orchestration::TaskStatusRes = call_orch(
        &host,
        "task_status",
        serde_json::to_value(TaskStatusReq {
            task_id: del.task.task_id,
        })
        .unwrap(),
    );
    assert!(status.task.summary.unwrap().contains("Follow-up summary"));
    let listed_default: Value = call_orch(&host, "list_threads", json!({}));
    assert_eq!(listed_default["threads"].as_array().unwrap().len(), 0);
    let listed_all: Value = call_orch(&host, "list_threads", json!({ "include_subagents": true }));
    assert_eq!(listed_all["threads"].as_array().unwrap().len(), 1);
}

#[test]
fn launch_thread_mints_unique_global_thread_ids_and_saves_thread_model() {
    let host = FakeHost::default();
    let launch = |title: &str| -> nacho_contracts::orchestration::LaunchThreadRes {
        call_orch(
            &host,
            "launch_thread",
            serde_json::to_value(LaunchThreadReq {
                title: title.to_owned(),
                caller_session_id: None,
                message: Some("Begin".to_owned()),
                provider_id: None,
                model: None,
                reasoning_effort: None,
                permission_mode: None,
                runtime_id: None,
                project_id: None,
                mode: TaskMode::Wait,
            })
            .unwrap(),
        )
    };
    let first = launch("First thread");
    let second = launch("Second thread");
    for id in [&first.session.id, &second.session.id] {
        let hex = id.strip_prefix("thread-").expect("thread- prefix");
        assert_eq!(hex.len(), 32);
        assert!(hex.chars().all(|ch| ch.is_ascii_hexdigit()));
    }
    assert_ne!(first.session.id, second.session.id);
    let saved_model = host
        .kv
        .lock()
        .unwrap()
        .get(&("thread_model".to_owned(), first.session.id.clone()))
        .cloned()
        .expect("thread_model saved");
    assert_eq!(saved_model["provider_id"], "mock");
    assert_eq!(saved_model["model"], "mock-model");
}

#[derive(Default)]
struct PeerHost {
    inner: FakeHost,
    launched: Mutex<Vec<crate::peer::PeerLaunchReq>>,
    sent: Mutex<Vec<crate::peer::PeerSendReq>>,
    read_ids: Mutex<Vec<String>>,
    waited_ids: Mutex<Vec<String>>,
}

fn peer_meta(id: String, title: String, source: nacho_contracts::session::TitleSource) -> SessionMeta {
    SessionMeta {
        id,
        title,
        title_source: source,
        parent_session_id: None,
        forked_from_seq: None,
        kind: SessionKind::Thread,
        archived: false,
        created_at_ms: 10,
        updated_at_ms: 20,
    }
}

impl Host for PeerHost {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        self.inner.call(service, method, input)
    }

    fn emit<'a>(
        &'a self,
        topic: &'a str,
        data: Value,
    ) -> HostFuture<'a, Result<(), HostError>> {
        self.inner.emit(topic, data)
    }

    fn has_peer_threads(&self) -> bool {
        true
    }

    fn peer_launch_thread<'a>(
        &'a self,
        req: crate::peer::PeerLaunchReq,
    ) -> HostFuture<'a, Option<Result<nacho_contracts::orchestration::LaunchThreadRes, HostError>>>
    {
        let id = req.thread_id.clone();
        let title = req.title.clone();
        let started = req.message.is_some();
        self.launched.lock().unwrap().push(req);
        Box::pin(async move {
            Some(Ok(nacho_contracts::orchestration::LaunchThreadRes {
                session: peer_meta(id, title, nacho_contracts::session::TitleSource::Seed),
                started,
                summary: None,
            }))
        })
    }

    fn peer_list_threads<'a>(
        &'a self,
        _req: crate::peer::ListThreadsReq,
    ) -> HostFuture<'a, Option<Result<crate::peer::ListThreadsRes, HostError>>> {
        let launched = self.launched.lock().unwrap().clone();
        Box::pin(async move {
            Some(Ok(crate::peer::ListThreadsRes {
                threads: launched
                    .into_iter()
                    .map(|req| crate::peer::ThreadEntry {
                        session: peer_meta(
                            req.thread_id,
                            req.title,
                            nacho_contracts::session::TitleSource::Seed,
                        ),
                        running: true,
                    })
                    .collect(),
            }))
        })
    }

    fn peer_read_thread<'a>(
        &'a self,
        req: ReadThreadReq,
    ) -> HostFuture<'a, Option<Result<nacho_contracts::orchestration::ReadThreadRes, HostError>>>
    {
        self.read_ids.lock().unwrap().push(req.thread_id.clone());
        Box::pin(async move {
            Some(Ok(nacho_contracts::orchestration::ReadThreadRes {
                session: Some(peer_meta(
                    req.thread_id,
                    "Remote peer".into(),
                    nacho_contracts::session::TitleSource::Auto,
                )),
                events: Vec::new(),
                running: true,
            }))
        })
    }

    fn peer_set_thread_archived<'a>(
        &'a self,
        req: SetThreadArchivedReq,
    ) -> HostFuture<'a, Option<Result<SetThreadArchivedRes, HostError>>> {
        let known = self.launched.lock().unwrap().iter().any(|p| p.thread_id == req.thread_id);
        Box::pin(async move {
            if !known {
                return Some(Err(HostError::new("forbidden", "Unauthorized thread")));
            }
            Some(Ok(SetThreadArchivedRes {
                thread_id: req.thread_id,
                archived: req.archived,
            }))
        })
    }

    fn peer_send_to_thread<'a>(
        &'a self,
        req: crate::peer::PeerSendReq,
    ) -> HostFuture<'a, Option<Result<nacho_contracts::orchestration::SendThreadRes, HostError>>>
    {
        let id = req.thread_id.clone();
        self.sent.lock().unwrap().push(req);
        Box::pin(async move {
            Some(Ok(nacho_contracts::orchestration::SendThreadRes {
                thread_id: id,
                dispatched: true,
                summary: None,
            }))
        })
    }

    fn peer_wait_thread<'a>(
        &'a self,
        req: WaitThreadReq,
    ) -> HostFuture<'a, Option<Result<nacho_contracts::orchestration::WaitThreadRes, HostError>>>
    {
        self.waited_ids.lock().unwrap().push(req.thread_id.clone());
        Box::pin(async move {
            Some(Ok(nacho_contracts::orchestration::WaitThreadRes {
                thread_id: req.thread_id,
                settled: true,
                running: false,
                active_children: 0,
                summary: Some("Peer finished".into()),
            }))
        })
    }
}

#[test]
fn peer_threads_routes_top_level_launches_and_remote_calls() {
    use nacho_contracts::orchestration::{
        LaunchThreadRes, ReadThreadRes, SendThreadRes, WaitThreadRes,
    };

    let host = PeerHost::default();
    let launched: LaunchThreadRes = call_orch(
        &host,
        "launch_thread",
        serde_json::to_value(LaunchThreadReq {
            title: "Cloud peer".into(),
            caller_session_id: Some("parent-root".into()),
            message: Some("Do work".into()),
            provider_id: None,
            model: None,
            reasoning_effort: None,
            permission_mode: None,
            runtime_id: None,
            project_id: Some("proj-1".into()),
            mode: TaskMode::Async,
        })
        .unwrap(),
    );
    assert!(launched.session.id.starts_with("thread-"));
    assert!(launched.started);
    assert!(!host.inner.sessions.lock().unwrap().contains_key(&launched.session.id));
    assert_eq!(host.launched.lock().unwrap()[0].project_id.as_deref(), Some("proj-1"));

    let listed: crate::peer::ListThreadsRes = call_orch(&host, "list_threads", json!({}));
    assert_eq!(listed.threads[0].session.id, launched.session.id);

    let read: ReadThreadRes = call_orch(&host, "read_thread", json!({ "thread_id": launched.session.id }));
    assert_eq!(read.session.unwrap().title, "Remote peer");
    assert_eq!(host.read_ids.lock().unwrap().as_slice(), std::slice::from_ref(&launched.session.id));

    let sent: SendThreadRes = call_orch(
        &host,
        "send_to_thread",
        json!({ "thread_id": launched.session.id, "message": "Next step" }),
    );
    assert!(sent.dispatched);
    assert_eq!(host.sent.lock().unwrap().len(), 1);

    let waited: WaitThreadRes = call_orch(&host, "wait_thread", json!({ "thread_id": launched.session.id }));
    assert!(waited.settled);
    assert_eq!(waited.summary.as_deref(), Some("Peer finished"));
    assert_eq!(host.waited_ids.lock().unwrap().as_slice(), &[launched.session.id]);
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

#[test]
fn archive_routes_to_the_peer_and_propagates_denials() {
    let host = PeerHost::default();
    let launch: nacho_contracts::orchestration::LaunchThreadRes =
        call_orch(&host, "launch_thread", json!({"title":"Helper"}));
    for archived in [true, false] {
        let result: SetThreadArchivedRes = call_orch(
            &host,
            "set_thread_archived",
            json!({"thread_id": launch.session.id, "archived": archived}),
        );
        assert_eq!(result.thread_id, launch.session.id);
        assert_eq!(result.archived, archived);
    }
    assert_eq!(archive_error(&host, "other"), "forbidden");
    assert!(host.sent.lock().unwrap().is_empty());
    assert!(host.inner.sessions.lock().unwrap().is_empty());
}

#[test]
fn peer_tools_attribute_messages_to_the_invoking_session() {
    let host = PeerHost::default();
    let invoke = |tool, arguments| {
        let result: Value = call_orch(&host, "invoke_tool", json!({
            "session_id": "sender",
            "tool_name": tool,
            "arguments": arguments,
        }));
        assert_eq!(result["ok"], true);
    };
    invoke("launch_thread", json!({
        "title": "New thread", "message": "Start", "caller_session_id": "other"
    }));
    invoke("send_to_thread", json!({"thread_id": "target", "message": "Next"}));
    let launch = host.launched.lock().unwrap();
    let send = host.sent.lock().unwrap();
    assert_eq!(launch[0].agent.as_ref().unwrap().session_id, "sender");
    assert_eq!(send[0].agent, launch[0].agent);
}

#[test]
fn peer_threads_keeps_local_subagent_reads_local() {
    use nacho_contracts::orchestration::{DelegateTaskRes, ReadThreadRes};

    let host = PeerHost::default();
    let del: DelegateTaskRes = call_orch(
        &host,
        "delegate_task",
        serde_json::to_value(DelegateTaskReq {
            parent_session_id: "parent-root".into(),
            task: "Local child work".into(),
            title: Some("Child".into()),
            role: TaskRole::Research,
            mode: TaskMode::Wait,
            isolation: WorkspaceIsolation::Shared,
            provider_id: None,
            model: None,
            reasoning_effort: None,
            permission_mode: None,
            runtime_id: None,
        })
        .unwrap(),
    );
    let child_read: ReadThreadRes = call_orch(
        &host,
        "read_thread",
        json!({ "thread_id": del.task.child_session_id }),
    );
    assert_eq!(child_read.session.unwrap().id, del.task.child_session_id);
    assert!(host.read_ids.lock().unwrap().is_empty());
}

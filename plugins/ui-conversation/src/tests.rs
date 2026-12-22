use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Mutex;

use nacho_contracts::agent::{LoopPhase, RunTurnReq, TurnRes};
use nacho_contracts::runtime::{
    GetThreadRuntimeReq, ListRuntimesRes, RuntimeReadiness, RuntimeTarget, SetDefaultRuntimeReq,
    SetThreadRuntimeReq, ThreadRuntimeRes,
};
use nacho_contracts::services;
use nacho_contracts::topics;
use nacho_contracts::session::{
    CreateSessionReq, ForkSessionReq, SessionEvent, SessionKind, SessionMeta,
};
use nacho_contracts::storage::{KvGetReq, KvPutReq};
use nacho_contracts::ui::{UiActionRes, UiSurface};
use serde_json::{Value, json};

use crate::api;
use crate::host::{Host, HostError, HostFuture};
use crate::manifest::SERVICE;

mod remote;
mod turns;

#[derive(Default)]
struct FakeHost {
    voice: Option<Value>,
    activity: Mutex<Value>,
    store: Mutex<BTreeMap<(String, String), Value>>,
    sessions: Mutex<Vec<SessionMeta>>,
    events: Mutex<BTreeMap<String, Vec<SessionEvent>>>,
    providers: Mutex<Value>,
    projects: Mutex<Value>,
    project_files: Mutex<Value>,
    kernel: Mutex<Value>,
    plugin_repos: Mutex<Value>,
    devtools: Mutex<Option<Value>>,
    runtimes: Mutex<ListRuntimesRes>,
    assignments: Mutex<BTreeMap<String, String>>,
    runtime_turns: Mutex<Vec<RunTurnReq>>,
    task_views: Mutex<Vec<Value>>,
    timers: Mutex<Vec<Value>>,
    registry_missing: bool,
    orchestration_missing: bool,
    turn_error: Option<HostError>,
    bindings: Mutex<Vec<Value>>,
    runtime_sets: Mutex<Vec<SetThreadRuntimeReq>>,
    calls: Mutex<Vec<String>>,
    emitted: Mutex<Vec<(String, Value)>>,
    running: Mutex<bool>,
    steers: Mutex<Vec<Value>>,
    runtime_steers: Mutex<Vec<Value>>,
    runtime_followups: Mutex<Vec<Value>>,
    followups_list: Mutex<Value>,
    remote_running: Mutex<Vec<String>>,
    command_reply: Mutex<Option<Result<Value, HostError>>>,
    command_requests: Mutex<Vec<Value>>,
    command_list: Mutex<Value>,
    settings_sections: Mutex<Vec<Value>>,
}

impl FakeHost {
    fn handle(&self, service: &str, method: &str, input: Value) -> Result<Value, HostError> {
        match (service, method) {
            (services::THREAD_TITLES, "activity") => Ok(self.title_activity()),
            (services::STORAGE, "kv_compare_put") => self.kv_compare_put(input),
            (services::STORAGE, "kv_get") => self.kv_get(input),
            (services::STORAGE, "kv_list") => self.kv_list(input),
            (services::STORAGE, "kv_put") => self.kv_put(input),
            (services::STORAGE, "kv_delete") => self.kv_delete(input),
            (services::SESSION, "list_sessions") => Ok(json!({ "sessions": self.sessions() })),
            (services::SESSION, "create_session") => self.create_session(input),
            (services::SESSION, "fork_session") => self.fork_session(input),
            (services::SESSION, "get_events") => self.get_events(input),
            (services::FILE_STORE, method) => attachments::stored_image(method, input),
            (services::WORKSPACE, "snapshot") => Ok(json!({ "files": {} })),
            (services::KERNEL_CONTROL, "status") => Ok(self.kernel()),
            (services::KERNEL_CONTROL, "enable_plugin") => Ok(json!({ "enabled": true })),
            (services::KERNEL_CONTROL, "disable_plugin") => Ok(json!({ "disabled": true })),
            (services::KERNEL_CONTROL, "unload_plugin") => Ok(json!({ "unloaded": true })),
            (services::KERNEL_CONTROL, "load_plugin_file") => {
                Ok(json!({ "plugin_id": "custom.tool", "reloaded": false }))
            }
            (services::PROVIDERS, method) => self.handle_providers(method, input),
            (services::PROJECTS, "list_files") => Ok(self.project_files.lock().unwrap_or_else(|e| e.into_inner()).clone()),
            (services::PROJECTS, "list") => Ok(self.projects()),
            (services::PROJECTS, "git_status") => Ok(self.git_status()),
            (services::PROJECTS, "bind_session") => self.bind(input),
            (services::PROJECTS, _) => Ok(Value::Null),
            ("service.runtime.remote", "read_attachment") => Ok(attachments::remote_file(input)),
            (services::RUNTIMES, "list") => Ok(json!(self.runtimes())),
            (services::RUNTIMES, "get_thread_runtime") => self.get_thread_runtime(input),
            (services::RUNTIMES, "set_thread_runtime") => self.set_thread_runtime(input),
            (services::RUNTIMES, "set_default") => self.set_default(input),
            (services::RUNTIMES, "run_turn") => self.run_turn(input),
            (services::RUNTIMES, "steer") if self.remote_mounted() => self.steer_runtime(input),
            (services::RUNTIMES, "followups_read") => self.followups_read(input),
            (services::RUNTIMES, "followups_apply") => self.followups_apply(input),
            (services::RUNTIMES, "cancel_turn") => Ok(Value::Null),
            (services::RUNTIMES, "turn_status") if self.remote_mounted() => {
                self.remote_turn_status(input)
            }
            (services::COMMANDS, "run") => self.run_command(input),
            (services::COMMANDS, "list") => Ok(self.command_list()),
            (services::ORCHESTRATION, "list_task_views") => self.list_task_views(input),
            (services::TIMER, method @ ("schedule" | "cancel" | "cancel_owner")) => {
                self.handle_timer(method, input)
            }
            (services::LOOP, m) => self.handle_loop(m, input),
            ("service.ui.shell", m) => self.handle_shell(m, input),
            (services::PLUGIN_REPOS, "get_state" | "update_all") => {
                Ok(self.plugin_repos.lock().unwrap_or_else(|e| e.into_inner()).clone())
            }
            (services::PLUGIN_REPOS, _) => Ok(Value::Null),
            (services::DEVTOOLS, "get_permissions") => self
                .devtools
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
                .ok_or_else(|| HostError::new("service_not_found", "devtools missing")),
            (services::BROWSER_AUTH, "open_url") => Ok(json!({ "opened": true })),
            _ => Err(HostError::new("unknown", format!("unknown call {service}.{method}"))),
        }
    }

    fn handle_timer(&self, method: &str, input: Value) -> Result<Value, HostError> {
        if method == "schedule" {
            self.timers
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(input);
            return Ok(json!({ "timer_id": "t", "delay_ms": 1000 }));
        }
        Ok(json!({ "cancelled": true }))
    }

    fn git_status(&self) -> Value {
        json!({
            "is_repo": true,
            "branch": "main",
            "files": [],
            "total_additions": 7,
            "total_deletions": 2
        })
    }

    fn list_task_views(&self, input: Value) -> Result<Value, HostError> {
        if self.orchestration_missing {
            return Err(HostError::new(
                "service_not_found",
                "service 'service.orchestration' not found",
            ));
        }
        let parent = input.get("parent_session_id").and_then(Value::as_str);
        let views = self.task_views.lock().unwrap_or_else(|e| e.into_inner());
        let tasks: Vec<Value> = views
            .iter()
            .filter(|view| {
                parent.is_none_or(|id| view.get("parent_session_id").and_then(Value::as_str) == Some(id))
            })
            .cloned()
            .collect();
        Ok(json!({ "tasks": tasks }))
    }

    fn title_activity(&self) -> Value {
        self.activity
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn kv_compare_put(&self, input: Value) -> Result<Value, HostError> {
        let request: nacho_contracts::storage::KvComparePutReq = decode(input)?;
        let mut store = self.store.lock().unwrap_or_else(|e| e.into_inner());
        let key = (request.write.namespace, request.write.key);
        if store.get(&key) != request.expected.as_ref() {
            return Ok(json!(false));
        }
        store.insert(key, request.write.value);
        Ok(json!(true))
    }

    fn kv_delete(&self, input: Value) -> Result<Value, HostError> {
        let request: nacho_contracts::storage::KvDeleteReq = decode(input)?;
        self.store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&(request.namespace, request.key));
        Ok(Value::Null)
    }

    fn handle_providers(&self, method: &str, input: Value) -> Result<Value, HostError> {
        match method {
            "get_state" | "refresh_models" => Ok(self.providers()),
            "sync_stale_models" => {
                let mut state = self.providers();
                let changed = input
                    .get("simulate_changed")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                if let Some(obj) = state.as_object_mut() {
                    obj.insert("changed".to_owned(), json!(changed));
                }
                Ok(state)
            }
            "resolve_model" => Ok(self.resolve_model(input)),
            "select_model" | "set_reasoning" => {
                let mut state = self.providers.lock().unwrap_or_else(|e| e.into_inner());
                if method == "select_model" {
                    state["active_provider_id"] = input["provider_id"].clone();
                    state["active_model"] = input["model"].clone();
                }
                if method == "set_reasoning"
                    || !input["reasoning_effort"].is_null()
                    || !input["reasoning_effort_value"].is_null()
                {
                    state["active_reasoning_effort"] = input["reasoning_effort"].clone();
                    state["active_reasoning_effort_value"] =
                        input["reasoning_effort_value"].clone();
                }
                Ok(state.clone())
            }
            _ => Ok(Value::Null),
        }
    }

    fn steer_runtime(&self, input: Value) -> Result<Value, HostError> {
        let mut steers = self
            .runtime_steers
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        steers.push(input);
        Ok(json!({ "queued": steers.len() }))
    }

    fn followups_read(&self, input: Value) -> Result<Value, HostError> {
        let mut list = self
            .followups_list
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if !list.is_object() {
            list = json!({ "items": [], "paused": false });
        }
        list["session_id"] = input["session_id"].clone();
        Ok(list)
    }

    fn followups_apply(&self, input: Value) -> Result<Value, HostError> {
        self.runtime_followups
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(input.clone());
        let mut list = self.followups_read(input)?;
        if let Some(obj) = list.as_object_mut() {
            obj.insert("item_id".to_owned(), json!("fu-new"));
        }
        Ok(list)
    }

    fn remote_turn_status(&self, input: Value) -> Result<Value, HostError> {
        let running = self
            .remote_running
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .contains(&input["session_id"].as_str().unwrap_or_default().to_owned());
        Ok(json!({ "session_id": input["session_id"], "running": running, "step": 0 }))
    }

    fn handle_loop(&self, method: &str, input: Value) -> Result<Value, HostError> {
        match method {
            "turn_status" => {
                let running = *self.running.lock().unwrap_or_else(|e| e.into_inner());
                Ok(json!({ "session_id": "", "running": running, "step": 1, "detail": null }))
            }
            "steer" => {
                let mut steers = self.steers.lock().unwrap_or_else(|e| e.into_inner());
                steers.push(input);
                Ok(json!({ "queued": steers.len() }))
            }
            _ => Err(HostError::new("unknown", format!("loop.{method}"))),
        }
    }

    fn command_list(&self) -> Value {
        self.command_list
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn run_command(&self, input: Value) -> Result<Value, HostError> {
        self.command_requests
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(input);
        self.command_reply
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .unwrap_or_else(|| {
                Err(HostError::new(
                    "service_not_found",
                    "service.commands not found",
                ))
            })
    }

    fn handle_shell(&self, method: &str, input: Value) -> Result<Value, HostError> {
        match method {
            "register_slot_provider" => Ok(Value::Null),
            "render_slot" => {
                if input.get("slot").and_then(Value::as_str) == Some("right_drawer") {
                    Ok(json!({ "nodes": [{ "type": "text", "value": "mock-right-drawer" }] }))
                } else {
                    Ok(json!({ "nodes": [] }))
                }
            }
            "list_extensions" => {
                let sections = self
                    .settings_sections
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                Ok(json!({ "settings_sections": sections }))
            }
            _ => Err(HostError::new("unknown", format!("shell.{method}"))),
        }
    }

    fn remote_mounted(&self) -> bool {
        !self
            .remote_running
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .is_empty()
    }

    fn kv_get(&self, input: Value) -> Result<Value, HostError> {
        let request: KvGetReq = decode(input)?;
        let store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        let value = store.get(&(request.namespace, request.key)).cloned();
        Ok(json!({ "value": value }))
    }

    fn kv_list(&self, input: Value) -> Result<Value, HostError> {
        let request: nacho_contracts::storage::KvListReq = decode(input)?;
        let store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        let entries: Vec<_> = store
            .iter()
            .filter(|((ns, key), _)| ns == &request.namespace && key.starts_with(&request.prefix))
            .map(|((_, key), value)| json!({"key":key, "value":value}))
            .collect();
        Ok(json!({"entries":entries}))
    }

    fn kv_put(&self, input: Value) -> Result<Value, HostError> {
        let request: KvPutReq = decode(input)?;
        self.store
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert((request.namespace, request.key), request.value);
        Ok(Value::Null)
    }

    fn sessions(&self) -> Vec<SessionMeta> {
        self.sessions
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    fn create_session(&self, input: Value) -> Result<Value, HostError> {
        let request: CreateSessionReq = decode(input)?;
        let meta = SessionMeta {
            id: request.id,
            title: request.title,
            title_source: Default::default(),
            parent_session_id: None,
            forked_from_seq: None,
            kind: SessionKind::Thread,
            archived: false,
            created_at_ms: 0,
            updated_at_ms: 0,
        };
        self.sessions
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(meta.clone());
        Ok(json!(meta))
    }

    fn fork_session(&self, input: Value) -> Result<Value, HostError> {
        let request: ForkSessionReq = decode(input)?;
        let meta = SessionMeta {
            id: request.new_session_id,
            title: request.title,
            title_source: Default::default(),
            parent_session_id: Some(request.source_session_id),
            forked_from_seq: Some(1),
            kind: SessionKind::Fork,
            archived: false,
            created_at_ms: 0,
            updated_at_ms: 0,
        };
        Ok(json!(meta))
    }

    fn get_events(&self, input: Value) -> Result<Value, HostError> {
        let request: nacho_contracts::session::GetEventsReq = decode(input)?;
        let events = self
            .events
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&request.session_id)
            .cloned()
            .unwrap_or_default();
        Ok(json!({ "events": events }))
    }

    fn providers(&self) -> Value {
        self.providers
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    fn resolve_model(&self, input: Value) -> Value {
        let state = self.providers();
        json!({
            "config": {
                "provider": input.get("provider_id").unwrap_or(&state["active_provider_id"]),
                "model": input.get("model").unwrap_or(&state["active_model"]),
                "reasoning_effort": input.get("reasoning_effort").filter(|v| !v.is_null()).unwrap_or(&state["active_reasoning_effort"]),
                "reasoning_effort_value": input.get("reasoning_effort_value").filter(|v| !v.is_null()).cloned().unwrap_or_else(|| state["active_reasoning_effort_value"].clone()),
                "base_url": null,
                "api_key": null,
                "max_tokens": null
            },
            "provider_label": "Anthropic",
            "supports_audio": state["active_supports_audio"],
            "supports_vision": state["active_supports_vision"].as_bool().unwrap_or(false),
            "ready": state["ready"]
        })
    }

    fn projects(&self) -> Value {
        self.projects
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    fn kernel(&self) -> Value {
        self.kernel
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    fn bind(&self, input: Value) -> Result<Value, HostError> {
        self.bindings
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(input);
        Ok(Value::Null)
    }

    fn runtimes(&self) -> ListRuntimesRes {
        self.runtimes
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    fn get_thread_runtime(&self, input: Value) -> Result<Value, HostError> {
        let request: GetThreadRuntimeReq = decode(input)?;
        let assignments = self
            .assignments
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        let runtime_id = assignments
            .get(&request.session_id)
            .cloned()
            .unwrap_or_else(|| "local".to_owned());
        Ok(json!(ThreadRuntimeRes {
            session_id: request.session_id,
            runtime_id
        }))
    }

    fn set_thread_runtime(&self, input: Value) -> Result<Value, HostError> {
        let request: SetThreadRuntimeReq = decode(input)?;
        self.runtime_sets
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(request);
        Ok(Value::Null)
    }

    fn set_default(&self, input: Value) -> Result<Value, HostError> {
        let request: SetDefaultRuntimeReq = decode(input)?;
        self.runtimes
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .default_runtime_id = request.runtime_id;
        Ok(Value::Null)
    }

    fn run_turn(&self, input: Value) -> Result<Value, HostError> {
        let request: RunTurnReq = decode(input)?;
        let turn = TurnRes {
            session_id: request.session_id.clone(),
            turn_id: 1,
            step: 1,
            phase: LoopPhase::Completed {
                answer: "done".to_owned(),
            },
            steps_executed: 1,
        };
        self.runtime_turns
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(request);
        Ok(json!(turn))
    }

    fn seed_studio(&self, value: Value) {
        self.store
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(("ui_state".to_owned(), "studio".to_owned()), value);
    }

    fn studio(&self) -> Value {
        self.store
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&("ui_state".to_owned(), "studio".to_owned()))
            .cloned()
            .unwrap_or(Value::Null)
    }
}

impl Host for FakeHost {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        self.calls
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(format!("{service}.{method}"));
        let result = if service == services::VOICE && method == "status" {
            self.voice.clone().ok_or_else(|| HostError::new("missing", "No voice plugin"))
        } else if service == services::RUNTIMES && self.registry_missing {
            Err(HostError::new(
                "kernel",
                "service 'service.runtimes' not found",
            ))
        } else if service == services::RUNTIMES
            && matches!(method, "run_turn" | "resume")
            && let Some(error) = &self.turn_error
        {
            Err(error.clone())
        } else {
            self.handle(service, method, input)
        };
        Box::pin(async move {
            if method == "followups_apply" {
                let mut first = true;
                std::future::poll_fn(|cx| {
                    if std::mem::take(&mut first) {
                        cx.waker().wake_by_ref();
                        std::task::Poll::Pending
                    } else {
                        std::task::Poll::Ready(())
                    }
                })
                .await;
            }
            result
        })
    }

    fn emit<'a>(&'a self, topic: &'a str, data: Value) -> HostFuture<'a, Result<(), HostError>> {
        self.emitted
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push((topic.to_owned(), data));
        Box::pin(async { Ok(()) })
    }
}

fn block_on<F: Future>(future: F) -> F::Output {
    let mut future = std::pin::pin!(future);
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    loop {
        if let std::task::Poll::Ready(value) = future.as_mut().poll(&mut context) {
            return value;
        }
    }
}

fn decode<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, HostError> {
    serde_json::from_value(value).map_err(|error| HostError::new("decode", error.to_string()))
}

#[allow(clippy::unwrap_used)]
fn render(host: &FakeHost) -> String {
    block_on(api::dispatch(host, SERVICE, "render_ui", Value::Null))
        .unwrap()
        .to_string()
}

#[allow(clippy::unwrap_used)]
fn action(host: &FakeHost, action_id: &str, payload: Value) -> UiActionRes {
    let request = json!({
        "surface_id": "center-stage",
        "plugin_id": "nacho.ui.conversation",
        "service": SERVICE,
        "action_id": action_id,
        "payload": payload,
    });
    let value = block_on(api::dispatch(host, SERVICE, "ui_action", request)).unwrap();
    serde_json::from_value(value).unwrap()
}

fn provider_state(ready: bool) -> Value {
    json!({
        "providers": [
            {
                "id": "anthropic",
                "plugin_id": "nacho.provider.anthropic",
                "service": "service.provider.anthropic",
                "label": "Anthropic",
                "icon": "<svg viewBox=\"0 0 24 24\"></svg>",
                "protocol": "anthropic",
                "default_base_url": "api.anthropic.com/v1",
                "requires_key": true,
                "env_var": "ANTHROPIC_API_KEY",
                "models": ["claude-sonnet-4-5", "claude-opus-4-1"],
                "key_source": if ready { "stored" } else { "missing" },
                "masked_key": "sk-••••abcd"
            },
            {
                "id": "ollama",
                "label": "Ollama (Local)",
                "protocol": "openai-compatible",
                "default_base_url": "127.0.0.1:11434/v1",
                "requires_key": false,
                "env_var": null,
                "models": ["qwen2.5-coder:14b"],
                "key_source": "not_required"
            }
        ],
        "active_provider_id": "anthropic",
        "active_model": "claude-sonnet-4-5",
        "ready": ready
    })
}

fn target(
    id: &str,
    label: &str,
    icon: &str,
    readiness: RuntimeReadiness,
    connect: Option<&str>,
) -> RuntimeTarget {
    RuntimeTarget {
        id: id.to_owned(),
        plugin_id: format!("nacho.runtime.{id}"),
        service: format!("service.runtime.{id}"),
        label: label.to_owned(),
        icon: icon.to_owned(),
        description: "runtime target".to_owned(),
        connection_id: None,
        priority: 0,
        enabled: true,
        readiness,
        status_detail: None,
        connect_action: connect.map(str::to_owned),
        connect_label: connect.map(|_| "Sign in".to_owned()),
        disconnect_action: connect.map(|_| "sign_out".to_owned()),
        deploy_plan: None,
        inventory: None,
        capabilities: Vec::new(),
    }
}

fn runtimes(ready: bool) -> ListRuntimesRes {
    ListRuntimesRes {
        runtimes: vec![
            target("local", "This machine", "laptop", RuntimeReadiness::Ready, None),
            target(
                "remote",
                "Remote",
                "cloud",
                if ready {
                    RuntimeReadiness::Ready
                } else {
                    RuntimeReadiness::NeedsAuth
                },
                Some("sign_in"),
            ),
        ],
        default_runtime_id: "local".to_owned(),
    }
}

fn projects() -> Value {
    json!({
        "projects": [{
            "id": "nacho",
            "name": "nacho",
            "root_path": "/workspace/nacho",
            "git_branch": "feature/app-store",
            "changed_count": 2
        }],
        "active_project_id": "nacho"
    })
}

fn kernel() -> Value {
    json!({
        "plugins": [
            {"id": "nacho.github", "version": "0.1.0", "provides": ["service.github"], "requires": ["service.http"], "state": "Active"},
            {"id": "nacho.provider.anthropic", "version": "0.1.0", "provides": ["service.provider.anthropic"], "requires": ["service.providers"], "state": "Active"},
            {"id": "nacho.runtime.local", "version": "0.1.0", "provides": ["service.runtime.local"], "requires": ["service.runtimes"], "state": "Active"},
            {"id": "nacho.ui.sidebar", "version": "0.1.0", "provides": ["service.ui.sidebar"], "requires": ["service.ui"], "state": "Disabled"},
            {"id": "nacho.ui.shell", "version": "0.1.0", "provides": ["service.ui.shell"], "requires": ["service.ui"], "state": "Active"},
            {"id": "nacho.host.kernel-control", "version": "0.1.0", "provides": ["service.kernel_control"], "requires": [], "state": "Active"}
        ],
        "active_services": [],
        "active_subscriptions": 0,
        "active_interceptors": 0,
        "active_scopes": 0,
        "active_handles": 0
    })
}

mod attachments;
mod commands;
mod editorial;
mod empty_response;
mod plugin_identity;
mod suggest;

#[test]
fn plugins_page_exposes_all_plugins_uniformly_with_controls() {
    let host = FakeHost {
        kernel: Mutex::new(kernel()),
        providers: Mutex::new(provider_state(true)),
        runtimes: Mutex::new(runtimes(true)),
        projects: Mutex::new(projects()),
        ..FakeHost::default()
    };
    host.seed_studio(json!({ "active_view": "plugins", "sidebar_open": true }));
    let tree = render(&host);
    for needle in [
        "Customize",
        "Installed · 6",
        "plugins-tab-installed",
        "plugins-tab-local",
        "Load local WASM",
        "nacho.github",
        "nacho.provider.anthropic",
        "nacho.runtime.local",
        "nacho.ui.shell",
        "nacho.ui.sidebar",
        "nacho.host.kernel-control",
        "plugin-toggle-nacho.ui.shell",
        "plugin-toggle-nacho.provider.anthropic",
        "plugin-toggle-nacho.runtime.local",
        "plugin-toggle-nacho.host.kernel-control",
        "plugin-unload-nacho.ui.shell",
        "plugin-unload-nacho.provider.anthropic",
        "Provider Anthropic",
        "toggle_plugin",
        "confirm_remove",
        "load_plugin_file",
        "<svg viewBox=\\\"0 0 24 24\\\"></svg>",
    ] {
        assert!(tree.contains(needle), "missing {needle}");
    }
    assert!(!tree.contains("plugin-sections"));
    assert!(!tree.contains("window_controls"));
    host.seed_studio(json!({ "active_view": "plugins", "sidebar_open": false }));
    assert!(render(&host).contains("window_controls"));
    host.seed_studio(json!({ "active_view": "plugins", "sidebar_open": true }));
    assert!(
        action(
            &host,
            "browse_plugins",
            json!({"detail":"nacho.ui.shell","confirm_remove":true})
        )
        .ok
    );
    let detail = render(&host);
    assert!(detail.contains("unload_plugin"));
    assert!(detail.contains("plugins-crumb-root"));
    assert!(detail.contains("UI Shell"));
    assert!(!tree.contains("Protected core runtime"));
    assert!(!tree.contains("Providers & Runtimes"));
    assert!(!tree.contains("Marketplace"));
    assert!(!tree.contains("provider-anthropic"));
}

#[test]
fn plugin_actions_toggle_unload_and_load_file() {
    let host = FakeHost {
        kernel: Mutex::new(kernel()),
        providers: Mutex::new(provider_state(true)),
        runtimes: Mutex::new(runtimes(true)),
        projects: Mutex::new(projects()),
        ..FakeHost::default()
    };
    host.seed_studio(json!({ "active_view": "plugins" }));
    assert!(action(&host, "toggle_plugin", json!({ "plugin_id": "nacho.ui.shell", "checked": false })).ok);
    assert!(action(&host, "toggle_plugin", json!({ "plugin_id": "nacho.ui.sidebar", "checked": true })).ok);
    assert!(action(&host, "unload_plugin", json!({ "plugin_id": "nacho.host.kernel-control" })).ok);
    assert!(action(&host, "load_plugin_file", json!({ "fields": { "plugin_wasm_path": "/tmp/custom.wasm" } })).ok);
    let calls = host.calls.lock().unwrap_or_else(|e| e.into_inner()).clone();
    for expected in [
        "service.kernel_control.disable_plugin",
        "service.kernel_control.enable_plugin",
        "service.kernel_control.unload_plugin",
        "service.kernel_control.load_plugin_file",
    ] {
        assert!(calls.iter().any(|c| c == expected), "missing {expected}");
    }
}

#[test]
fn plugin_filters_narrow_visible_rows() {
    let host = FakeHost {
        kernel: Mutex::new(kernel()),
        providers: Mutex::new(provider_state(true)),
        runtimes: Mutex::new(runtimes(true)),
        projects: Mutex::new(projects()),
        ..FakeHost::default()
    };
    host.seed_studio(json!({ "active_view": "plugins" }));
    assert!(action(&host, "set_plugin_filter", json!({ "filter": "inactive" })).ok);
    let inactive_tree = render(&host);
    assert!(inactive_tree.contains("nacho.ui.sidebar"));
    assert!(!inactive_tree.contains("plugin-toggle-nacho.github"));

    assert!(action(&host, "set_plugin_filter", json!({ "filter": "all" })).ok);
    assert!(action(&host, "set_plugin_search", json!({ "query": "anthropic" })).ok);
    let searched = render(&host);
    assert!(searched.contains("nacho.provider.anthropic"));
    assert!(!searched.contains("plugin-toggle-nacho.github"));
}

#[test]
fn settings_page_omits_models_tab_and_defaults_to_lowest_ordered_section() {
    let host = FakeHost {
        providers: Mutex::new(provider_state(true)),
        runtimes: Mutex::new(runtimes(false)),
        projects: Mutex::new(projects()),
        ..FakeHost::default()
    };
    host.seed_studio(json!({
        "active_view": "settings",
        "settings_tab": "models"
    }));
    let fallback_tree = render(&host);
    assert!(!fallback_tree.contains("Model providers"));
    assert!(!fallback_tree.contains("settings-tab-models"));
    for needle in [
        "Settings",
        "settings-tab-runtimes",
        "settings-tab-workspaces",
        "Execution Runtimes",
        "fade_in",
    ] {
        assert!(fallback_tree.contains(needle), "missing {needle}");
    }

    let resolved_without_agents = action(&host, "set_settings_tab", json!({ "tab": "models" }));
    assert!(resolved_without_agents.ok);
    assert_eq!(resolved_without_agents.data["settings_tab"], "runtimes");

    host.settings_sections
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(json!({
            "id": "agents",
            "label": "Agents",
            "icon": "bot",
            "slot": "settings:agents",
            "order": 10,
            "replaces": ["sandboxes", "acp-agents", "compute"]
        }));
    host.seed_studio(json!({ "active_view": "settings" }));
    let agents_tree = render(&host);
    assert!(!agents_tree.contains("Model providers"));
    assert!(!agents_tree.contains("settings-tab-models"));
    assert!(agents_tree.contains("settings-tab-agents"));
    assert!(agents_tree.contains("Agents"));

    let resolved_with_agents = action(&host, "set_settings_tab", json!({ "tab": "models" }));
    assert!(resolved_with_agents.ok);
    assert_eq!(resolved_with_agents.data["settings_tab"], "agents");
}

#[test]
fn settings_page_renders_semantic_status_banner() {
    let host = FakeHost {
        providers: Mutex::new(provider_state(false)),
        runtimes: Mutex::new(runtimes(false)),
        projects: Mutex::new(projects()),
        ..FakeHost::default()
    };
    host.seed_studio(json!({
        "active_view": "settings",
        "status_banner": "Connected — claude-sonnet-4-5"
    }));
    let tree = render(&host);
    assert!(tree.contains("Execution Runtimes"));
    assert!(tree.contains("circle-check"));
    assert!(tree.contains("success_soft"));
}

#[test]
fn toggle_pin_model_persists_pin_state_in_dropdowns() {
    let host = FakeHost {
        providers: Mutex::new(provider_state(true)),
        runtimes: Mutex::new(runtimes(true)),
        projects: Mutex::new(projects()),
        ..FakeHost::default()
    };
    let before = render(&host);
    assert!(before.contains("\"action_id\":\"toggle_pin_model\""));
    assert!(before.contains("\"pinned\":false"));
    assert!(!before.contains("\"pinned\":true"));
    let res = action(
        &host,
        "toggle_pin_model",
        json!({ "provider_id": "anthropic", "model": "claude-sonnet-4-5" }),
    );
    assert!(res.ok);
    let after = render(&host);
    assert!(after.contains("\"pinned\":true"));
    let res_unpin = action(
        &host,
        "toggle_pin_model",
        json!({ "provider_id": "anthropic", "model": "claude-sonnet-4-5" }),
    );
    assert!(res_unpin.ok);
    let after_unpin = render(&host);
    assert!(!after_unpin.contains("\"pinned\":true"));
}

#[test]
fn settings_page_switches_between_runtimes_and_workspaces_tabs() {
    let host = FakeHost {
        providers: Mutex::new(provider_state(true)),
        runtimes: Mutex::new(runtimes(false)),
        projects: Mutex::new(projects()),
        ..FakeHost::default()
    };
    host.seed_studio(json!({ "active_view": "settings" }));
    assert!(action(&host, "set_settings_tab", json!({ "tab": "runtimes" })).ok);
    let runtimes_tree = render(&host);
    assert!(runtimes_tree.contains("Execution Runtimes"));
    assert!(runtimes_tree.contains("runtime-connect-remote"));

    assert!(action(&host, "set_settings_tab", json!({ "tab": "workspaces" })).ok);
    let workspaces_tree = render(&host);
    assert!(workspaces_tree.contains("Local Workspaces"));
    assert!(workspaces_tree.contains("workspace_path"));
}

#[test]
fn chat_composer_exposes_runtime_project_and_model_dropdowns() {
    let host = FakeHost {
        providers: Mutex::new(provider_state(true)),
        runtimes: Mutex::new(runtimes(true)),
        projects: Mutex::new(projects()),
        ..FakeHost::default()
    };
    let tree = render(&host);
    assert!(tree.contains("composer-runtime-dd"));
    assert!(tree.contains("composer-project-dd"));
    assert!(tree.contains("composer-model-dd"));
    assert!(tree.contains("claude-sonnet-4-5"));
    assert!(tree.contains("menu_animation"));
    assert!(tree.contains("slide_down"));
    assert!(!tree.contains("Inspect changes"));
    assert!(!tree.contains("Connect model"));
    assert!(tree.contains("feature/app-store"));
    assert!(tree.contains("fade_in"));
}

#[test]
fn chat_header_shows_real_git_totals_only_in_active_threads() {
    let host = FakeHost {
        providers: Mutex::new(provider_state(true)),
        runtimes: Mutex::new(runtimes(true)),
        projects: Mutex::new(projects()),
        ..FakeHost::default()
    };
    let empty_tree = render(&host);
    assert!(!empty_tree.contains("conv-drawer-changes"));
    assert!(!empty_tree.contains("mock-right-drawer"));
    assert!(empty_tree.contains("composer-project-dd"));
    assert!(!empty_tree.contains("\"name\":\"git-branch\""));

    host.seed_studio(json!({ "selected_session_id": "sess-1" }));
    host.events
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(
            "sess-1".to_owned(),
            vec![tool_event(1, "user_message", json!({ "content": "hi" }))],
        );
    let tree = render(&host);
    assert!(tree.contains("file-diff"));
    assert!(tree.contains("\"label\":\"+7 -2\""));
    assert!(!tree.contains("Workbench"));
    assert!(tree.contains("mock-right-drawer"));
    assert!(!tree.contains("composer-project-dd"));
    assert!(!tree.contains("\"name\":\"git-branch\""));
}

fn find_node_by_id<'a>(value: &'a Value, id: &str) -> Option<&'a Value> {
    find_node(value, "id", id)
}

fn find_node<'a>(value: &'a Value, field: &str, id: &str) -> Option<&'a Value> {
    if value.get(field).and_then(Value::as_str) == Some(id) {
        return Some(value);
    }
    if let Some(map) = value.as_object() {
        for child in map.values() {
            if let Some(found) = find_node(child, field, id) {
                return Some(found);
            }
        }
    }
    if let Some(items) = value.as_array() {
        for item in items {
            if let Some(found) = find_node(item, field, id) {
                return Some(found);
            }
        }
    }
    None
}

#[test]
fn chat_header_workbench_toggle_is_icon_only_without_diff_totals() {
    let host = FakeHost {
        providers: Mutex::new(provider_state(true)),
        runtimes: Mutex::new(runtimes(true)),
        ..FakeHost::default()
    };
    host.seed_studio(json!({ "selected_session_id": "sess-clean" }));
    host.events
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(
            "sess-clean".to_owned(),
            vec![tool_event(1, "user_message", json!({ "content": "hi" }))],
        );

    let open_val = block_on(api::dispatch(&host, SERVICE, "render_ui", Value::Null)).expect("render");
    let open_btn = find_node_by_id(&open_val, "conv-drawer-changes").expect("workbench toggle");
    assert_eq!(open_btn["icon"], "panel-right");
    assert!(open_btn["label"].is_null());
    assert_eq!(open_btn["variant"], "icon");
    assert_eq!(open_btn["tooltip"], "Hide workbench");
    assert!(!open_val.to_string().contains("Workbench"));

    host.seed_studio(json!({ "selected_session_id": "sess-clean", "drawer": "closed" }));
    let closed_val = block_on(api::dispatch(&host, SERVICE, "render_ui", Value::Null)).expect("render");
    let closed_btn = find_node_by_id(&closed_val, "conv-drawer-changes").expect("workbench toggle");
    assert_eq!(closed_btn["icon"], "panel-right");
    assert!(closed_btn["label"].is_null());
    assert_eq!(closed_btn["variant"], "icon");
    assert_eq!(closed_btn["tooltip"], "Show workbench");
    assert!(!closed_val.to_string().contains("Workbench"));
}

#[test]
fn prompt_without_provider_switches_to_settings_and_banners() {
    let host = FakeHost {
        providers: Mutex::new(provider_state(false)),
        runtimes: Mutex::new(runtimes(true)),
        projects: Mutex::new(projects()),
        ..FakeHost::default()
    };
    let response = action(&host, "send_prompt", json!({"fields": {"prompt": "build it"}}));
    assert!(!response.ok);
    let studio = host.studio();
    assert_eq!(studio["active_view"], "settings");
    assert!(studio["status_banner"].as_str().is_some());
    assert!(host.runtime_turns.lock().expect("turns").is_empty());
}

#[test]
fn prompt_with_ready_provider_binds_and_dispatches() {
    let host = FakeHost {
        providers: Mutex::new(provider_state(true)),
        runtimes: Mutex::new(runtimes(true)),
        projects: Mutex::new(projects()),
        ..FakeHost::default()
    };
    let response = action(&host, "send_prompt", json!({"fields": {"prompt": "review the code"}}));
    assert!(response.ok);
    let turns = host.runtime_turns.lock().expect("turns");
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].model_config.model, "claude-sonnet-4-5");
    assert_eq!(host.bindings.lock().expect("bindings").len(), 1);
    assert_eq!(host.runtime_sets.lock().expect("sets").len(), 1);
    assert_eq!(host.studio()["active_view"], "chat");
    let emitted = host.emitted.lock().expect("emitted");
    let title = emitted
        .iter()
        .find(|(topic, _)| topic == topics::THREAD_TITLE_REQUEST)
        .expect("title request");
    assert_eq!(title.1["content"], "review the code");
    assert!(
        title.1["session_id"]
            .as_str()
            .is_some_and(|id| !id.is_empty())
    );
}

#[test]
fn render_returns_center_stage_surface() {
    let host = FakeHost {
        providers: Mutex::new(provider_state(true)),
        runtimes: Mutex::new(runtimes(true)),
        projects: Mutex::new(projects()),
        ..FakeHost::default()
    };
    let value = block_on(api::dispatch(&host, SERVICE, "render_ui", Value::Null)).expect("render");
    let surface: UiSurface = serde_json::from_value(value).expect("surface");
    assert_eq!(surface.id, "nacho.ui.conversation.center-stage");
    assert_eq!(surface.priority, 100);
}

fn tool_event(seq: u64, kind: &str, payload: Value) -> SessionEvent {
    SessionEvent {
        seq,
        session_id: "sess-tools".to_owned(),
        kind: kind.to_owned(),
        payload,
    }
}

#[test]
fn tool_rows_show_description_and_distinct_file_operations() {
    let host = FakeHost {
        providers: Mutex::new(provider_state(true)),
        runtimes: Mutex::new(runtimes(true)),
        projects: Mutex::new(projects()),
        ..FakeHost::default()
    };
    host.seed_studio(json!({ "selected_session_id": "sess-tools" }));
    host.events
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(
            "sess-tools".to_owned(),
            vec![
                tool_event(1, "tool_call", json!({ "call_id": "c-bash", "name": "code_exec", "arguments": { "code": "fetch('https://example.com')", "description": "Fetch Remote egress IP" } })),
                tool_event(2, "tool_result", json!({ "call_id": "c-bash", "result": { "ok": true, "summary": "Fetch Remote egress IP", "output": "1.1.1.1" } })),
                tool_event(3, "tool_call", json!({ "call_id": "c-read", "name": "read_file", "arguments": { "path": "src/main.rs" } })),
                tool_event(4, "tool_result", json!({ "call_id": "c-read", "result": { "ok": true, "file_path": "src/main.rs", "output": "fn main() {}" } })),
                tool_event(5, "tool_call", json!({ "call_id": "c-write", "name": "write_file", "arguments": { "path": "scratch.txt", "content": "a\nb\nc\n" } })),
                tool_event(6, "tool_result", json!({ "call_id": "c-write", "result": { "ok": true, "file_path": "scratch.txt", "additions": 3, "deletions": 1 } })),
                tool_event(7, "user_message", json!({ "content": "hello user" })),
                tool_event(8, "assistant_message", json!({ "content": "hello assistant" })),
            ],
        );
    let tree = render(&host);
    assert!(tree.contains("Fetch Remote egress IP"));
    assert!(tree.contains("Edited scratch.txt"));
    assert!(tree.contains("\"title\":\"src/main.rs\""));
    assert!(tree.contains("Read file"));
    assert!(tree.contains("Write file"));
    assert!(tree.contains("\"+3 -1\""));
    assert!(tree.contains("Copy message"));
    assert!(tree.contains("Copy message link"));
    assert!(tree.contains("Fork from this response"));
    assert!(!tree.contains("msg-fork-7"));
    assert!(tree.contains("msg-fork-8"));
}

fn mock_auth_repos_state() -> Value {
    json!({
        "auto_update": true,
        "contracts_version": "0.1.0",
        "updates_available": 0,
        "catalog": [],
        "sources": [
            {
                "id": "corp",
                "name": "Corp Plugins",
                "url": "https://plugins.corp.test",
                "enabled": true,
                "fingerprint": "AAAA BBBB",
                "plugin_count": 0,
                "auth": {
                    "allowed_hosts": ["plugins.corp.test"],
                    "methods": [
                        { "kind": "oauth_pkce", "label": "Sign in with Corp SSO", "icon": "shield", "scopes": ["plugins:read"] }
                    ]
                },
                "auth_state": { "state": "signed_out" }
            },
            {
                "id": "gh-pending",
                "name": "Private GH",
                "url": "https://gh.example.test",
                "enabled": true,
                "plugin_count": 2,
                "auth_state": {
                    "state": "pending_device",
                    "method_label": "Sign in with GitHub",
                    "user_code": "WXYZ-9999",
                    "verification_uri": "https://github.com/login/device"
                }
            },
            {
                "id": "gh-connected",
                "name": "Team Repo",
                "url": "https://team.example.test",
                "enabled": true,
                "plugin_count": 5,
                "auth_state": {
                    "state": "signed_in",
                    "method_label": "GitHub",
                    "identity": "@octocat"
                }
            }
        ]
    })
}

#[test]
fn repositories_tab_renders_dynamic_auth_states_and_actions() {
    let host = FakeHost {
        kernel: Mutex::new(kernel()),
        providers: Mutex::new(provider_state(true)),
        runtimes: Mutex::new(runtimes(true)),
        projects: Mutex::new(projects()),
        plugin_repos: Mutex::new(mock_auth_repos_state()),
        ..FakeHost::default()
    };
    host.seed_studio(json!({ "active_view": "plugins" }));
    assert!(action(&host, "set_plugin_tab", json!({ "tab": "repos" })).ok);
    let tree = render(&host);
    for needle in [
        "Sign in with Corp SSO",
        "Hosts: plugins.corp.test · Scopes: plugins:read",
        "WXYZ-9999",
        "Complete sign-in",
        "Open browser",
        "Signed in · @octocat",
        "Authenticated via GitHub",
        "Sign out",
    ] {
        assert!(tree.contains(needle), "missing {needle}");
    }
    let res = action(
        &host,
        "start_plugin_repo_auth",
        json!({ "repo_id": "corp", "method_index": 0 }),
    );
    assert!(res.ok);
    assert!(
        host.calls
            .lock()
            .expect("calls")
            .iter()
            .any(|c| c == "service.plugin_repos.start_auth")
    );
}

fn assert_model_trigger(tree: &str, model: &str, effort: Option<&str>) {
    use nacho_contracts::ui::UiNode;

    let surface = serde_json::from_str::<UiSurface>(tree).ok();
    let trigger = surface
        .as_ref()
        .and_then(|s| find_dropdown(&s.root, "composer-model-dd"));
    let labels = match trigger {
        Some(UiNode::Dropdown {
            label, subtitle, ..
        }) => Some((label.as_str(), subtitle.as_deref())),
        _ => None,
    };
    assert_eq!(labels, Some((model, effort)));
}

#[test]
fn model_dropdown_filters_reasoning_levels_and_hosts_workbench_below_header() {
    let mut state = provider_state(true);
    state["active_reasoning_effort"] = json!("high");
    state["active_reasoning_levels"] = json!(["low", "medium", "high"]);
    let host = FakeHost {
        providers: Mutex::new(state),
        runtimes: Mutex::new(runtimes(true)),
        projects: Mutex::new(projects()),
        ..FakeHost::default()
    };
    host.seed_studio(json!({ "selected_session_id": "sess-r" }));
    host.events
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(
            "sess-r".to_owned(),
            vec![tool_event(1, "user_message", json!({ "content": "hi" }))],
        );
    let tree = render(&host);
    assert_model_trigger(&tree, "claude-sonnet-4-5", Some("High"));
    for needle in [
        "\"title\":\"Current model\"",
        "\"subtitle\":\"claude-sonnet-4-5\"",
        "\"id\":\"reasoning-level-low\"",
        "\"id\":\"reasoning-level-medium\"",
        "\"id\":\"reasoning-level-high\"",
        "\"action_id\":\"set_reasoning\"",
        "mock-right-drawer",
        "\"id\":\"conv-drawer-changes\"",
        "\"action_id\":\"toggle_panel\"",
    ] {
        assert!(tree.contains(needle), "missing {needle}");
    }
    assert!(!tree.contains("conv-toggle-panel"));
    assert!(!tree.contains("conv-drawer-agents"));
    assert!(!tree.contains("conv-jump-settings"));
    assert!(!tree.contains("\"id\":\"reasoning-level-auto\""));
    assert!(!tree.contains("\"id\":\"reasoning-level-off\""));
    assert!(!tree.contains("\"id\":\"reasoning-level-extra\""));
    let res = action(&host, "set_reasoning", json!({ "reasoning_effort": "high" }));
    assert!(res.ok);
    assert!(
        host.calls
            .lock()
            .expect("calls")
            .iter()
            .any(|c| c == "service.providers.set_reasoning")
    );

    let plain_host = FakeHost {
        providers: Mutex::new(provider_state(true)),
        runtimes: Mutex::new(runtimes(true)),
        projects: Mutex::new(projects()),
        ..FakeHost::default()
    };
    let plain_tree = render(&plain_host);
    assert!(!plain_tree.contains("\"title\":\"Reasoning\""));
}

#[test]
fn model_dropdown_shows_native_harness_reasoning_efforts() {
    let mut state = provider_state(true);
    state["active_reasoning_effort"] = Value::Null;
    state["active_reasoning_effort_value"] = json!("turbo");
    state["active_reasoning_levels"] = json!([]);
    state["active_reasoning_options"] = json!([
        { "value": "low", "label": "Low", "effort": "low" },
        { "value": "turbo", "label": "Max Harness" }
    ]);
    let host = FakeHost {
        providers: Mutex::new(state),
        runtimes: Mutex::new(runtimes(true)),
        projects: Mutex::new(projects()),
        ..FakeHost::default()
    };
    host.seed_studio(json!({ "selected_session_id": "sess-native" }));
    host.events
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(
            "sess-native".to_owned(),
            vec![tool_event(1, "user_message", json!({ "content": "hi" }))],
        );
    let tree = render(&host);
    assert_model_trigger(&tree, "claude-sonnet-4-5", Some("Max Harness"));
    for needle in [
        "\"label\":\"Max Harness\"",
        "\"label\":\"Low\"",
        "\"id\":\"reasoning-level-native-1\"",
        "\"reasoning_effort_value\":\"turbo\"",
    ] {
        assert!(tree.contains(needle), "missing {needle}");
    }
    assert!(!tree.contains("\"label\":\"Thinking · Max Harness\""));
    assert!(!tree.contains("\"id\":\"reasoning-level-auto\""));
    assert!(!tree.contains("\"id\":\"reasoning-level-extra\""));
    assert!(
        action(
            &host,
            "set_reasoning",
            json!({ "reasoning_effort": null, "reasoning_effort_value": "turbo" }),
        )
        .ok
    );
    assert_eq!(
        host.providers()["active_reasoning_effort_value"],
        json!("turbo")
    );
}

#[test]
fn model_without_native_reasoning_exposes_no_reasoning_items() {
    let mut state = provider_state(true);
    state["active_reasoning_levels"] = json!([]);
    state["active_reasoning_options"] = json!([]);
    let host = FakeHost {
        providers: Mutex::new(state),
        runtimes: Mutex::new(runtimes(true)),
        projects: Mutex::new(projects()),
        ..FakeHost::default()
    };
    host.seed_studio(json!({ "selected_session_id": "sess-none" }));
    host.events
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(
            "sess-none".to_owned(),
            vec![tool_event(1, "user_message", json!({ "content": "hi" }))],
        );
    let tree = render(&host);
    assert_model_trigger(&tree, "claude-sonnet-4-5", None);
    assert!(!tree.contains("\"action_id\":\"set_reasoning\""));
    assert!(!tree.contains("\"id\":\"reasoning-level-auto\""));
}

#[test]
fn voice_selection_uses_native_only_for_audio_in_auto_mode() {
    let mut state = provider_state(true);
    state["active_supports_audio"] = json!(true);
    let mut host = FakeHost {
        providers: Mutex::new(state),
        runtimes: Mutex::new(runtimes(true)),
        projects: Mutex::new(projects()),
        ..FakeHost::default()
    };
    let local = json!({"transcribe":{
        "plugin_id":"test", "service":services::VOICE, "action_id":"transcribe", "payload":null
    }});
    host.voice = Some(json!({"mode":"auto","dictation":local}));
    let auto = render(&host);
    assert!(auto.contains("\"supports_audio\":true"));
    assert!(!auto.contains("\"transcribe\""));
    host.voice = Some(json!({"mode":"local","dictation":local}));
    let forced = render(&host);
    assert!(!forced.contains("\"supports_audio\":true"));
    assert!(forced.contains("\"transcribe\""));
    host.providers.lock().unwrap()["active_supports_audio"] = json!(false);
    host.voice = Some(json!({"mode":"auto","dictation":local}));
    assert!(render(&host).contains("\"transcribe\""));
    *host.providers.lock().unwrap() = provider_state(false);
    let disconnected = render(&host);
    assert!(disconnected.contains("\"transcribe\""));
    assert!(!disconnected.contains("\"supports_audio\":true"));
    host.voice = Some(json!({"mode":"interactive","dictation":null}));
    assert!(!render(&host).contains("\"transcribe\""));
}

#[test]
fn audio_only_turn_is_gated_on_selected_target_and_not_vision() {
    let clip = json!({
        "id":"voice", "name":"Voice message", "mime_type":"audio/wav",
        "size_bytes":46, "duration_ms":1,
        "data_base64":"UklGRiYAAABXQVZFZm10IBAAAAABAAEAgD4AAAB9AAACABAAZGF0YQIAAAAAAA=="
    });
    let mut state = provider_state(true);
    state["active_supports_vision"] = json!(false);
    let host = FakeHost {
        providers: Mutex::new(state),
        runtimes: Mutex::new(runtimes(true)),
        projects: Mutex::new(projects()),
        ..FakeHost::default()
    };
    let payload = json!({"audio":[clip]});
    assert!(!action(&host, "send_prompt", payload.clone()).ok);
    host.providers.lock().unwrap()["active_supports_audio"] = json!(true);
    assert!(render(&host).contains("\"supports_audio\":true"));
    assert!(action(&host, "send_prompt", payload).ok);
    let turns = host.runtime_turns.lock().unwrap();
    assert_eq!(turns.len(), 1);
    assert!(turns[0].prompt.is_empty());
    assert_eq!(turns[0].audio[0].id, "voice");
}

#[test]
fn sends_images_to_vision_models_and_rejects_text_only_models() {
    let image = json!({
        "id": "img_1",
        "name": "shot.png",
        "mime_type": "image/png",
        "size_bytes": 1200,
        "data_base64": "AAAA"
    });
    let mut text_state = provider_state(true);
    text_state["active_supports_vision"] = json!(false);
    let text_host = FakeHost {
        providers: Mutex::new(text_state),
        runtimes: Mutex::new(runtimes(true)),
        projects: Mutex::new(projects()),
        ..FakeHost::default()
    };
    let rejected = action(&text_host, "send_prompt", json!({ "text": "hi", "images": [image.clone()] }));
    assert!(!rejected.ok);
    assert!(rejected.message.unwrap_or_default().contains("does not support image attachments"));

    let mut vision_state = provider_state(true);
    vision_state["active_supports_vision"] = json!(true);
    let vision_host = FakeHost {
        providers: Mutex::new(vision_state),
        runtimes: Mutex::new(runtimes(true)),
        projects: Mutex::new(projects()),
        ..FakeHost::default()
    };
    let ok = action(
        &vision_host,
        "send_prompt",
        json!({ "text": "See [Image: shot.png; ref=img_1]", "images": [image.clone()] }),
    );
    assert!(ok.ok);
    let turns = vision_host.runtime_turns.lock().expect("turns");
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].images.len(), 1);
    assert_eq!(turns[0].images[0].id, "img_1");

    vision_host.events.lock().expect("events").insert(
        turns[0].session_id.clone(),
        vec![tool_event(
            1,
            "user_message",
            json!({ "content": "See [Image: shot.png; ref=img_1]", "images": [image] }),
        )],
    );
    let tree = render(&vision_host);
    assert!(tree.contains("\"type\":\"image_gallery\""));
    assert!(tree.contains("See [shot.png]"));
}

#[test]
fn deduplicates_resumed_tool_calls_by_call_id() {
    let host = FakeHost {
        providers: Mutex::new(provider_state(true)),
        runtimes: Mutex::new(runtimes(true)),
        projects: Mutex::new(projects()),
        ..FakeHost::default()
    };
    host.seed_studio(json!({ "selected_session_id": "sess-dedup" }));
    host.events
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(
            "sess-dedup".to_owned(),
            vec![
                tool_event(1, "user_message", json!({ "content": "build" })),
                tool_event(
                    2,
                    "tool_call",
                    json!({ "call_id": "call-1", "name": "run_command", "arguments": { "command": "cargo test", "description": "Run workspace tests" } }),
                ),
                tool_event(
                    3,
                    "tool_call",
                    json!({ "call_id": "call-1", "name": "run_command", "arguments": { "command": "cargo test", "description": "Run workspace tests" } }),
                ),
                tool_event(
                    4,
                    "tool_result",
                    json!({ "call_id": "call-1", "ok": true, "result": { "ok": true, "output": "ok" } }),
                ),
            ],
        );
    let tree = render(&host);
    assert_eq!(tree.matches("$ cargo test").count(), 1);
    assert!(tree.contains("Run workspace tests"));
}

#[test]
fn settings_permissions_tab_renders_scopes_and_degrades_cleanly() {
    let host = FakeHost {
        providers: Mutex::new(provider_state(true)),
        runtimes: Mutex::new(runtimes(true)),
        projects: Mutex::new(projects()),
        devtools: Mutex::new(Some(json!({
            "scopes": [
                {
                    "id": "live_ui",
                    "label": "Live UI Editing",
                    "description": "Edit theme and widgets live.",
                    "enabled": true,
                    "tools": ["ui_set_theme"]
                }
            ]
        }))),
        ..FakeHost::default()
    };
    host.seed_studio(json!({ "active_view": "settings", "settings_tab": "permissions" }));
    let active_tree = render(&host);
    assert!(active_tree.contains("Agent Self-Editing Permissions"));
    assert!(active_tree.contains("Live UI Editing"));
    assert!(active_tree.contains("Reset live UI overrides"));

    *host.devtools.lock().unwrap_or_else(|e| e.into_inner()) = None;
    let degraded_tree = render(&host);
    assert!(degraded_tree.contains("No devtools permission provider is active."));
}

#[test]
fn running_turn_renders_single_stop_button_and_enter_still_steers() {
    let host = FakeHost {
        providers: Mutex::new(provider_state(true)),
        runtimes: Mutex::new(runtimes(true)),
        projects: Mutex::new(projects()),
        running: Mutex::new(true),
        ..FakeHost::default()
    };
    host.seed_studio(json!({ "selected_session_id": "sess-run" }));
    host.events
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(
            "sess-run".to_owned(),
            vec![tool_event(1, "user_message", json!({ "content": "start" }))],
        );

    let tree = render(&host);
    assert!(tree.contains("\"id\":\"conv-stop\""));
    assert!(!tree.contains("\"id\":\"conv-send\""));
    assert!(!tree.contains("\"id\":\"conv-interrupt\""));
    assert!(!tree.contains("\"id\":\"conv-queue\""));
    assert!(tree.contains("Stop generating"));
    assert!(tree.contains("Enter steers · Tab queues…"));

    let res = action(
        &host,
        "send_prompt",
        json!({ "fields": { "prompt": "also check tests" } }),
    );
    assert!(res.ok);
    assert!(host.runtime_turns.lock().expect("turns").is_empty());
    assert!(host.steers.lock().unwrap().is_empty());
    let calls = host.runtime_followups.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["session_id"], "sess-run");
    assert_eq!(calls[0]["op"]["mode"], "steer");
    assert_eq!(calls[0]["op"]["content"], "also check tests");
}

#[test]
fn running_turn_bindings_default_to_enter_steer_and_tab_queue() {
    let host = FakeHost {
        providers: Mutex::new(provider_state(true)),
        runtimes: Mutex::new(runtimes(true)),
        projects: Mutex::new(projects()),
        running: Mutex::new(true),
        ..FakeHost::default()
    };
    host.seed_studio(json!({ "selected_session_id": "sess-run" }));
    host.events
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(
            "sess-run".to_owned(),
            vec![tool_event(1, "user_message", json!({ "content": "start" }))],
        );
    let tree = block_on(api::dispatch(&host, SERVICE, "render_ui", Value::Null)).unwrap();
    let composer = find_node(&tree, "type", "composer").unwrap();
    let bindings = composer["submit_bindings"].as_array().unwrap();
    for (key, mode) in [("Enter", "steer"), ("Tab", "queue")] {
        let binding = bindings.iter().find(|item| item["chord"] == key).unwrap();
        let target = &binding["target"];
        assert_eq!(target["action_id"], "send_prompt");
        assert_eq!(target["payload"]["session_id"], "sess-run");
        assert_eq!(target["payload"]["followup_mode"], mode);
    }
}

#[test]
fn running_turn_routes_explicit_queue_and_steer_modes() {
    for mode in ["queue", "steer"] {
        let host = FakeHost {
            providers: Mutex::new(provider_state(true)),
            runtimes: Mutex::new(runtimes(true)),
            projects: Mutex::new(projects()),
            running: Mutex::new(true),
            ..FakeHost::default()
        };
        host.seed_studio(json!({ "selected_session_id": "sess-run" }));
        host.events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                "sess-run".to_owned(),
                vec![tool_event(1, "user_message", json!({ "content": "start" }))],
            );
        let res = action(
            &host,
            "send_prompt",
            json!({
                "followup_mode": mode,
                "fields": { "prompt": "next step" }
            }),
        );
        assert!(res.ok, "{mode}: {:?}", res.message);
        assert!(host.steers.lock().expect("steers").is_empty());
        assert!(host.runtime_steers.lock().expect("runtime steers").is_empty());
        let calls = host.runtime_followups.lock().expect("followups");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0]["session_id"], "sess-run");
        assert_eq!(calls[0]["op"]["op"], "add");
        assert_eq!(calls[0]["op"]["mode"], mode);
        assert_eq!(calls[0]["op"]["content"], "next step");
    }
}

#[test]
fn explicit_followups_survive_an_idle_status_and_reject_stale_thread_actions() {
    let host = FakeHost::default();
    host.seed_studio(json!({"selected_session_id":"first"}));
    for mode in ["queue", "steer"] {
        let input = json!({"session_id":"first", "text":"next", "followup_mode":mode});
        assert!(action(&host, "send_prompt", input).ok);
    }
    assert!(host.runtime_turns.lock().unwrap().is_empty());
    host.seed_studio(json!({"selected_session_id":"second"}));
    *host.running.lock().unwrap() = true;
    assert!(
        !action(
            &host,
            "send_prompt",
            json!({"session_id":"first","text":"old"})
        )
        .ok
    );
    let stale = json!({"session_id":"first","text":"old","followup_mode":"steer"});
    for id in ["send_prompt", "stop_turn", "followup_clear"] {
        assert!(!action(&host, id, stale.clone()).ok);
    }
    let ops = host.runtime_followups.lock().unwrap();
    assert_eq!(ops.len(), 2);
    assert_eq!(ops[0]["op"]["mode"], "queue");
    assert_eq!(ops[1]["op"]["mode"], "steer");
    assert_eq!(host.studio()["selected_session_id"], "second");
}

#[test]
fn pending_followups_are_visible_until_acknowledged_and_never_duplicated() {
    let host = FakeHost {
        running: Mutex::new(true),
        ..FakeHost::default()
    };
    host.seed_studio(json!({"selected_session_id":"first"}));
    let submit = |mode: &str, text: &str| {
        let request = json!({
            "surface_id":"prompt", "plugin_id":"nacho.ui.conversation",
            "service":SERVICE, "action_id":"send_prompt",
            "payload":{"session_id":"first","followup_mode":mode,"text":text}
        });
        api::dispatch(&host, SERVICE, "ui_action", request)
    };
    let mut queued = std::pin::pin!(submit("queue", "after lunch"));
    let mut steer = std::pin::pin!(submit("steer", "change course"));
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(queued.as_mut().poll(&mut cx).is_pending());
    assert!(steer.as_mut().poll(&mut cx).is_pending());
    let tree = render(&host);
    assert!(tree.contains("Queuing…") && tree.contains("after lunch"));
    assert!(tree.contains("Steering…") && tree.contains("change course"));
    host.seed_studio(json!({"selected_session_id":"second"}));
    assert!(!render(&host).contains("change course"));
    host.seed_studio(json!({"selected_session_id":"first"}));
    let item = host.runtime_followups.lock().unwrap()[1]["op"].clone();
    *host.followups_list.lock().unwrap() = json!({"items":[item]});
    let tree = render(&host);
    assert_eq!(tree.matches("change course").count(), 1);
    assert_eq!(tree.matches("Steering…").count(), 1);
    assert_eq!(block_on(steer).unwrap()["ok"], true);
    assert!(render(&host).contains("Queuing…"));
    assert_eq!(block_on(queued).unwrap()["ok"], true);
    *host.followups_list.lock().unwrap() = Value::Null;
    let tree = render(&host);
    assert!(!tree.contains("after lunch") && !tree.contains("change course"));
}

#[test]
fn followup_tray_renders_items_and_management_actions() {
    let host = FakeHost {
        providers: Mutex::new(provider_state(true)),
        runtimes: Mutex::new(runtimes(true)),
        projects: Mutex::new(projects()),
        running: Mutex::new(true),
        followups_list: Mutex::new(json!({
            "items": [
                { "id": "fu-1", "mode": "queue", "content": "review the diff" },
                { "id": "fu-2", "mode": "hold", "content": "write release notes" }
            ],
            "paused": true
        })),
        ..FakeHost::default()
    };
    host.seed_studio(json!({ "selected_session_id": "sess-run" }));
    host.events
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(
            "sess-run".to_owned(),
            vec![tool_event(1, "user_message", json!({ "content": "start" }))],
        );
    let tree = render(&host);
    assert!(tree.contains("review the diff"));
    assert!(tree.contains("write release notes"));
    assert!(tree.contains("followup-up-fu-2"));
    assert!(tree.contains("followup-down-fu-1"));
    assert!(tree.contains("followup-remove-fu-1"));
    assert!(tree.contains("Resume queue"));

    let moved = action(
        &host,
        "followup_move_down",
        json!({ "id": "fu-1" }),
    );
    assert!(moved.ok);
    let removed = action(&host, "followup_remove", json!({ "id": "fu-2" }));
    assert!(removed.ok);
    let changed = action(
        &host,
        "followup_set_mode",
        json!({ "id": "fu-1", "mode": "steer" }),
    );
    assert!(changed.ok);
    let resumed = action(&host, "followup_set_paused", json!({ "paused": false }));
    assert!(resumed.ok);
    let calls = host.runtime_followups.lock().expect("followups");
    let ops: Vec<&str> = calls
        .iter()
        .map(|call| call["op"]["op"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(ops, ["move", "remove", "set_mode", "set_paused"]);
    assert_eq!(calls[0]["op"]["before_id"], Value::Null);
    assert_eq!(calls[2]["op"]["mode"], "steer");
    assert_eq!(calls[3]["op"]["paused"], false);
}

#[test]
fn running_remote_turn_routes_steer_through_runtimes() {
    let host = FakeHost {
        providers: Mutex::new(provider_state(true)),
        runtimes: Mutex::new(runtimes(true)),
        projects: Mutex::new(projects()),
        ..FakeHost::default()
    };
    host.remote_running
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push("sess-remote".to_owned());
    host.seed_studio(json!({ "selected_session_id": "sess-remote" }));
    host.events
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(
            "sess-remote".to_owned(),
            vec![tool_event(1, "user_message", json!({ "content": "start" }))],
        );

    let res = action(
        &host,
        "send_prompt",
        json!({ "fields": { "prompt": "check remote" } }),
    );
    assert!(res.ok);
    assert!(host.steers.lock().expect("loop steers").is_empty());
    assert!(host.runtime_steers.lock().unwrap().is_empty());
    let calls = host.runtime_followups.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["session_id"], "sess-remote");
    assert_eq!(calls[0]["op"]["mode"], "steer");
    assert_eq!(calls[0]["op"]["content"], "check remote");
}

fn subagent_host(orchestration_missing: bool) -> FakeHost {
    let host = FakeHost {
        providers: Mutex::new(provider_state(true)),
        runtimes: Mutex::new(runtimes(true)),
        projects: Mutex::new(projects()),
        orchestration_missing,
        ..FakeHost::default()
    };
    host.seed_studio(json!({ "selected_session_id": "sess-tools" }));
    host.events
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(
            "sess-tools".to_owned(),
            vec![
                tool_event(1, "user_message", json!({ "content": "go" })),
                tool_event(
                    2,
                    "tool_call",
                    json!({
                        "call_id": "d1",
                        "name": "delegate_task",
                        "arguments": { "title": "Investigate", "task": "Do work" }
                    }),
                ),
                tool_event(
                    3,
                    "tool_result",
                    json!({
                        "call_id": "d1",
                        "ok": true,
                        "result": {
                            "ok": true,
                            "summary": "Delegated task-1",
                            "output": "{\"task\":{\"task_id\":\"task-1\",\"child_session_id\":\"child-1\"}}"
                        }
                    }),
                ),
            ],
        );
    host
}

fn assert_contains_all(tree: &str, needles: &[&str]) {
    for needle in needles {
        assert!(tree.contains(needle), "missing {needle}");
    }
}

#[test]
fn subagent_cards_group_schedule_timer_and_toggle_children() {
    let host = subagent_host(false);
    host.task_views
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(json!({
            "task_id": "task-1",
            "parent_session_id": "sess-tools",
            "child_session_id": "child-1",
            "title": "Investigate workspace sync",
            "work_state": "working",
            "provider_id": "anthropic",
            "started_at_ms": 1_000,
            "revision": 2
        }));
    let tree = render(&host);
    assert_contains_all(
        &tree,
        &[
            "1 subagent",
            "1 working",
            "subagents-group-sess-tools-2",
            "chevron-down",
        ],
    );
    assert!(!tree.contains("conv-drawer-agents"));
    assert!(!tree.contains("subagent-row-task-1"));
    let timers = host.timers.lock().expect("timers").clone();
    assert!(timers.iter().any(|timer| {
        timer["delay_ms"] == 1000
            && timer["payload"]["session_id"] == "sess-tools"
            && timer["payload"]["kind"] == "subagents_tick"
            && timer["topic"] == nacho_contracts::topics::UI_SLOT_UPDATED
    }));
    let key = "subagents-group-sess-tools-2";
    assert_eq!(
        action(&host, "toggle_subagents_group", json!({ "key": key })).data["expanded"],
        json!(true)
    );
    let expanded = render(&host);
    assert_contains_all(
        &expanded,
        &[
            "subagent-row-task-1",
            "Investigate workspace sync",
            "\"action_id\":\"select_session\"",
            "\"session_id\":\"child-1\"",
            "chevron-up",
        ],
    );
    assert_eq!(
        action(&host, "toggle_subagents_group", json!({ "key": key })).data["expanded"],
        json!(false)
    );
}

#[test]
fn subagent_grouping_degrades_when_orchestration_is_unavailable() {
    let host = subagent_host(true);
    let tree = render(&host);
    assert!(!tree.contains("subagents-group"));
    assert!(tree.contains("tool-d1"));
    assert!(tree.contains(r#""title":"Investigate""#));
    assert!(tree.contains("Delegate task"));
    assert!(tree.contains("Watch subagent"));
}

fn subagent_composer_providers() -> Value {
    json!({
        "providers": [
            {
                "id": "acp_opencode",
                "label": "OpenCode",
                "protocol": "acp:opencode",
                "service": "service.acp_remote",
                "default_base_url": "",
                "requires_key": false,
                "key_source": "not_required",
                "models": ["alibaba-token-plan/deepseek-v4.1-flash-1214"],
                "model_labels": {
                    "alibaba-token-plan/deepseek-v4.1-flash-1214": "Alibaba Token Plan / DeepSeek"
                },
                "supported_permission_modes": ["full_access"]
            },
            {
                "id": "acp_vibe",
                "label": "Mistral Vibe",
                "protocol": "acp:vibe",
                "service": "service.acp_remote",
                "default_base_url": "",
                "requires_key": false,
                "key_source": "not_required",
                "models": ["mistral-large-4-0"],
                "model_labels": { "mistral-large-4-0": "Mistral Large 4" },
                "model_reasoning_levels": { "mistral-large-4-0": ["low", "high"] },
                "supported_permission_modes": ["full_access"]
            }
        ],
        "active_provider_id": "acp_opencode",
        "active_model": "alibaba-token-plan/deepseek-v4.1-flash-1214",
        "active_permission_mode": "full_access",
        "active_permission_modes": ["full_access"],
        "ready": true
    })
}

#[test]
fn subagent_composer_displays_task_view_model_and_do_context_readout() {
    let host = FakeHost {
        providers: Mutex::new(subagent_composer_providers()),
        runtimes: Mutex::new(runtimes(true)),
        projects: Mutex::new(projects()),
        ..FakeHost::default()
    };
    host.seed_studio(json!({ "selected_session_id": "sub-vibe-1" }));
    host.task_views
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(json!({
            "task_id": "task-vibe-1",
            "parent_session_id": "root-1",
            "child_session_id": "sub-vibe-1",
            "title": "ASCII Cat",
            "work_state": "result_available",
            "provider_id": "acp_vibe",
            "model": "mistral-large-4-0",
            "reasoning_effort": "low",
            "revision": 3
        }));
    host.events
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(
            "sub-vibe-1".to_owned(),
            vec![
                tool_event(1, "user_message", json!({ "content": "draw cat" })),
                tool_event(2, "assistant_message", json!({ "content": "meow" })),
                tool_event(
                    3,
                    "context_updated",
                    json!({ "prompt_tokens": 87_030, "context_window": 262_144 }),
                ),
            ],
        );
    let tree = render(&host);
    assert_model_trigger(&tree, "Mistral Large 4", Some("Low"));
    assert!(tree.contains("33% context"));
    assert!(!tree.contains("context_updated"));
}

fn seeded_conversation_cache() -> crate::cache::ConversationCache {
    use crate::cache::{CachedChatFrame, ConversationCache, LiveDraftState, LivePhase};
    use nacho_contracts::ui::{UiNode, UiTone};

    let mut cache = ConversationCache::new();
    let v1 = cache.version();
    let frame = CachedChatFrame {
        session_id: Some("sess-active".to_owned()),
        has_messages: true,
        live: LiveDraftState {
            phase: LivePhase::Running,
            detail: None,
            markdown: None,
            exec: Default::default(),
        },
        header: UiNode::Text {
            value: "hdr".to_owned(),
            tone: UiTone::Default,
            bold: false,
        },
        banner: None,
        history: crate::events::History {
            nodes: vec![UiNode::Text {
                value: "old-msg".to_owned(),
                tone: UiTone::Default,
                bold: false,
            }],
            ..Default::default()
        },
        dock: Some(UiNode::Spacer),
        drawer_nodes: Vec::new(),
        subagents_fp: 0,
    };
    cache.store_frame(v1, Some(frame));
    cache
}

#[test]
fn conversation_cache_emits_o1_patches_for_active_stream_and_ignores_background_sessions() {
    use crate::cache::{CacheMode, StreamEventOutcome};
    use nacho_contracts::ui::UiPatchOp;

    let mut cache = seeded_conversation_cache();
    assert_eq!(
        cache.on_agent_delta("sess-other", Some("bg"), Some("bg")),
        StreamEventOutcome::NoOp
    );
    assert_eq!(
        cache.on_agent_delta("sess-active", Some("Hel"), Some("Hel")),
        StreamEventOutcome::SlotUpdated
    );
    let (v2, mode, updated_frame) = cache.cached_tail_plan().expect("tail plan");
    assert_eq!(mode, CacheMode::TailFromMemory);
    assert_eq!(updated_frame.live.markdown.as_deref(), Some("Hel"));
    assert_eq!(updated_frame.history.nodes.len(), 1);
    cache.store_frame(v2, Some(updated_frame));

    assert_eq!(
        cache.on_stream_ui_updated("stream", Some("sess-active")),
        StreamEventOutcome::NoOp
    );
    assert_eq!(
        cache.on_agent_delta("sess-active", Some("lo"), Some("Hello")),
        StreamEventOutcome::Patch(UiPatchOp::SetMarkdownContent {
            id: "assistant-live-stream".to_owned(),
            content: "lo".to_owned(),
            append: true,
        })
    );
}

#[test]
fn conversation_cache_ignores_unrelated_slot_updates_and_matches_fast_key() {
    use crate::cache::{StreamEventOutcome, StreamFastKey};

    let mut cache = seeded_conversation_cache();
    let (v1, _, frame) = cache.cached_tail_plan().expect("seeded");
    let key = StreamFastKey {
        studio_fp: 42,
        events_fp: (10, 99),
        action_gen: 1,
        has_pending: false,
        subagents_fp: 0,
    };
    cache.store_fast_frame(v1, Some(frame), Some(key));
    assert!(cache.matching_fast_frame(Some("sess-active"), key).is_some());
    assert!(
        cache
            .matching_fast_frame(
                Some("sess-active"),
                StreamFastKey {
                    action_gen: 2,
                    ..key
                }
            )
            .is_none()
    );
    assert_eq!(
        cache.on_ui_updated(Some(&json!({ "kind": "state", "slot": "left_rail" }))),
        StreamEventOutcome::NoOp
    );
    assert!(cache.cached_tail_plan().is_some());

    assert_eq!(
        cache.on_ui_updated(Some(&json!({ "kind": "state", "slot": "center_stage" }))),
        StreamEventOutcome::NoOp
    );
    assert!(cache.cached_tail_plan().is_none());
}

mod execution;

#[test]
fn clean_error_message_strips_nested_plugin_error_prefixes() {
    let raw = "plugin error [kernel]: plugin error [remote_http]: authorization failed (HTTP 401)";
    assert_eq!(
        crate::api::clean_error_message(raw),
        "authorization failed (HTTP 401)"
    );
    assert_eq!(
        crate::api::clean_error_message("plain error message"),
        "plain error message"
    );
}

#[test]
fn running_turn_without_events_renders_thread_spinner_detail() {
    let host = FakeHost {
        providers: Mutex::new(provider_state(true)),
        runtimes: Mutex::new(runtimes(true)),
        projects: Mutex::new(projects()),
        running: Mutex::new(true),
        ..FakeHost::default()
    };
    host.seed_studio(json!({ "selected_session_id": "sess-starting" }));
    let value = block_on(api::dispatch(&host, SERVICE, "render_ui", Value::Null)).expect("render");
    let tree = value.to_string();
    assert!(tree.contains("\"id\":\"chat-scroll\""));
    assert!(tree.contains("\"id\":\"conv-stop\""));
    assert!(!tree.contains("What should we build"));
}

fn model_turn_event(seq: u64, content: &str, provider: &str, model: &str, effort: &str) -> SessionEvent {
    tool_event(
        seq,
        "user_message",
        json!({
            "content": content,
            "model": { "provider": provider, "model": model, "reasoning_effort": effort }
        }),
    )
}

#[test]
fn renders_model_switch_divider_between_turns_with_harness_icons_and_reasoning() {
    let host = FakeHost {
        providers: Mutex::new(json!({
            "providers": [{
                "id": "acp_alpha",
                "plugin_id": "nacho.acp.remote",
                "service": "service.acp_remote",
                "label": "Alpha Harness",
                "icon": "terminal",
                "protocol": "acp:alpha",
                "default_base_url": "",
                "requires_key": false,
                "models": ["model-a", "model-b"],
                "model_labels": { "model-a": "Alpha Fast", "model-b": "Alpha Smart" },
                "key_source": "not_required"
            }],
            "active_provider_id": "acp_alpha",
            "active_model": "model-b",
            "ready": true
        })),
        runtimes: Mutex::new(runtimes(true)),
        projects: Mutex::new(projects()),
        ..FakeHost::default()
    };
    host.seed_studio(json!({ "selected_session_id": "sess-switch" }));
    host.events.lock().expect("events").insert(
        "sess-switch".to_owned(),
        vec![
            model_turn_event(1, "first", "acp:alpha", "model-a", "high"),
            tool_event(2, "assistant_message", json!({ "content": "one" })),
            model_turn_event(3, "second", "acp:alpha", "model-a", "high"),
            tool_event(4, "assistant_message", json!({ "content": "two" })),
            model_turn_event(5, "third", "acp:alpha", "model-b", "high"),
        ],
    );
    let value = block_on(api::dispatch(&host, SERVICE, "render_ui", Value::Null)).expect("render");
    let tree = value.to_string();
    assert!(tree.contains("Alpha Fast · High"));
    assert!(tree.contains("Alpha Smart · High"));
    assert_eq!(tree.matches("\"name\":\"arrow-right\"").count(), 1);
}

#[test]
fn set_runtime_remembers_last_choice_and_binds_active_thread() {
    let host = FakeHost {
        providers: Mutex::new(provider_state(true)),
        runtimes: Mutex::new(runtimes(true)),
        projects: Mutex::new(projects()),
        ..FakeHost::default()
    };
    host.seed_studio(json!({ "selected_session_id": "sess-rt" }));
    let res = action(&host, "set_runtime", json!({ "runtime_id": "remote" }));
    assert!(res.ok);
    assert_eq!(
        host.runtimes.lock().expect("runtimes").default_runtime_id,
        "remote"
    );
    let sets = host.runtime_sets.lock().expect("sets");
    assert_eq!(sets.len(), 1);
    assert_eq!(sets[0].session_id, "sess-rt");
    assert_eq!(sets[0].runtime_id, "remote");
}

#[test]
fn set_project_empty_selects_no_workspace() {
    let host = FakeHost {
        providers: Mutex::new(provider_state(true)),
        runtimes: Mutex::new(runtimes(true)),
        projects: Mutex::new(projects()),
        ..FakeHost::default()
    };
    host.seed_studio(json!({ "selected_session_id": "sess-nw" }));
    let res = action(&host, "set_project", json!({ "project_id": "" }));
    assert!(res.ok);
    let bindings = host.bindings.lock().expect("bindings");
    assert_eq!(bindings.len(), 1);
    assert_eq!(bindings[0]["session_id"], "sess-nw");
    assert_eq!(bindings[0]["project_id"], "");
}

fn find_dropdown<'a>(node: &'a nacho_contracts::ui::UiNode, target_id: &str) -> Option<&'a nacho_contracts::ui::UiNode> {
    use nacho_contracts::ui::UiNode;
    match node {
        UiNode::Dropdown { id, .. } if id == target_id => Some(node),
        UiNode::Box { children, .. }
        | UiNode::Clickable { children, .. }
        | UiNode::Scroll { children, .. }
        | UiNode::Overlay { children, .. }
        | UiNode::Column { children, .. }
        | UiNode::Row { children, .. }
        | UiNode::Grid { children, .. }
        | UiNode::Card { children, .. }
        | UiNode::Collapsible { children, .. } => {
            children.iter().find_map(|child| find_dropdown(child, target_id))
        }
        UiNode::SplitPane { first, second, .. } => {
            find_dropdown(first, target_id).or_else(|| find_dropdown(second, target_id))
        }
        UiNode::Composer {
            bottom_left,
            bottom_right,
            ..
        } => bottom_left
            .iter()
            .chain(bottom_right.iter())
            .find_map(|child| find_dropdown(child, target_id)),
        _ => None,
    }
}

#[test]
fn composer_model_dropdown_places_refresh_in_header_and_configure_in_rail() {
    use nacho_contracts::ui::{DropdownAction, UiNode};

    let host = FakeHost {
        providers: Mutex::new(provider_state(true)),
        runtimes: Mutex::new(runtimes(true)),
        projects: Mutex::new(projects()),
        ..FakeHost::default()
    };
    let value = block_on(api::dispatch(&host, SERVICE, "render_ui", Value::Null)).expect("render");
    let surface: UiSurface = serde_json::from_value(value).expect("surface");
    let Some(UiNode::Dropdown {
        items,
        header_action,
        rail_actions,
        on_open_action,
        ..
    }) = find_dropdown(&surface.root, "composer-model-dd")
    else {
        panic!("missing composer-model-dd");
    };
    assert!(!items.iter().any(|item| {
        item.id == "composer-model-refresh" || item.id == "composer-model-configure"
    }));
    assert_eq!(
        header_action.as_ref(),
        Some(&DropdownAction {
            id: "composer-model-refresh".to_owned(),
            icon: "refresh-cw".to_owned(),
            tooltip: "Refresh models".to_owned(),
            spin_while_pending: true,
            keep_open: true,
            service: SERVICE.to_owned(),
            plugin_id: crate::manifest::ID.to_owned(),
            action_id: "refresh_models".to_owned(),
            payload: json!({}),
        })
    );
    assert_model_sync_and_configure_actions(on_open_action.as_ref(), rail_actions);
}

fn assert_model_sync_and_configure_actions(
    on_open_action: Option<&nacho_contracts::ui::DropdownAction>,
    rail_actions: &[nacho_contracts::ui::DropdownAction],
) {
    use nacho_contracts::ui::DropdownAction;
    assert_eq!(
        on_open_action,
        Some(&DropdownAction {
            id: "composer-model-sync-stale".to_owned(),
            icon: "refresh-cw".to_owned(),
            tooltip: "Sync models".to_owned(),
            spin_while_pending: false,
            keep_open: true,
            service: SERVICE.to_owned(),
            plugin_id: crate::manifest::ID.to_owned(),
            action_id: "sync_stale_models".to_owned(),
            payload: json!({}),
        })
    );
    assert_eq!(
        rail_actions,
        &[DropdownAction {
            id: "composer-model-configure".to_owned(),
            icon: "sliders-horizontal".to_owned(),
            tooltip: "Configure agents...".to_owned(),
            spin_while_pending: false,
            keep_open: false,
            service: "service.ui.shell".to_owned(),
            plugin_id: crate::manifest::ID.to_owned(),
            action_id: "set_view".to_owned(),
            payload: json!({ "view": "settings", "tab": "agents" }),
        }]
    );
}

#[test]
fn composer_model_dropdown_hides_refresh_when_unready_but_keeps_configure_in_rail() {
    use nacho_contracts::ui::UiNode;

    let unready_host = FakeHost {
        providers: Mutex::new(provider_state(false)),
        runtimes: Mutex::new(runtimes(true)),
        projects: Mutex::new(projects()),
        ..FakeHost::default()
    };
    let unready_value =
        block_on(api::dispatch(&unready_host, SERVICE, "render_ui", Value::Null)).expect("render");
    let unready_surface: UiSurface = serde_json::from_value(unready_value).expect("surface");
    let Some(UiNode::Dropdown {
        label,
        subtitle,
        header_action,
        rail_actions,
        on_open_action,
        ..
    }) = find_dropdown(&unready_surface.root, "composer-model-dd")
    else {
        panic!("missing unready composer-model-dd");
    };
    assert_eq!(label, "Select model");
    assert!(subtitle.is_none());
    assert!(header_action.is_none());
    assert!(on_open_action.is_none());
    assert_eq!(rail_actions.len(), 1);
    assert_eq!(rail_actions[0].id, "composer-model-configure");
}

#[test]
fn refresh_models_action_emits_update_without_setting_status_banner() {
    let host = FakeHost {
        providers: Mutex::new(provider_state(true)),
        runtimes: Mutex::new(runtimes(true)),
        projects: Mutex::new(projects()),
        ..FakeHost::default()
    };
    let res = action(&host, "refresh_models", json!({ "provider_id": "anthropic" }));
    assert!(res.ok);
    assert!(res.message.as_deref().is_some_and(|msg| msg.contains("Synced")));
    assert!(host.studio()["status_banner"].is_null());

    let all = action(&host, "refresh_models", json!({}));
    assert!(all.ok);
    assert!(all.message.as_deref().is_some_and(|msg| msg.contains("across")));
    assert!(host.studio()["status_banner"].is_null());
}

#[test]
fn sync_stale_models_action_runs_silently_without_status_banner() {
    let host = FakeHost {
        providers: Mutex::new(provider_state(true)),
        runtimes: Mutex::new(runtimes(true)),
        projects: Mutex::new(projects()),
        ..FakeHost::default()
    };
    let res = action(&host, "sync_stale_models", json!({}));
    assert!(res.ok);
    assert!(res.message.is_none());
    assert_eq!(res.data["changed"], json!(true));
    assert!(host.studio()["status_banner"].is_null());
}

#[test]
fn model_preview_preserves_catalog_labels_and_reports_only_known_capabilities() {
    use nacho_contracts::ui::UiNode;
    let mut state = provider_state(true);
    let preset = &mut state["providers"][0];
    preset["models"] = json!(["suite/blue", "suite/green"]);
    preset["model_labels"] = json!({
        "suite/blue": "Studio / Long shared prefix / Blue",
        "suite/green": "Studio / Long shared prefix / Green"
    });
    preset["model_vision"] = json!({"suite/green": true});
    preset["model_reasoning_levels"] = json!({"suite/green": ["high"], "suite/blue": ["off"]});
    let host = FakeHost {
        providers: Mutex::new(state),
        runtimes: Mutex::new(runtimes(true)),
        projects: Mutex::new(projects()),
        ..FakeHost::default()
    };
    let value = block_on(api::dispatch(&host, SERVICE, "render_ui", Value::Null)).expect("render");
    let surface: UiSurface = serde_json::from_value(value).expect("surface");
    let Some(UiNode::Dropdown { items, .. }) = find_dropdown(&surface.root, "composer-model-dd")
    else {
        panic!("missing dropdown");
    };
    assert_eq!(items[0].label, "Studio / Long shared prefix / Blue");
    assert!(items[0].detail.as_ref().expect("detail").tags.is_empty());
    let green = &items[1];
    assert_eq!(green.label, "Studio / Long shared prefix / Green");
    let detail = green.detail.as_ref().expect("detail");
    assert_eq!(detail.identifier.as_deref(), Some("suite/green"));
    assert_eq!(detail.tags, ["Vision", "Reasoning"]);
    assert_eq!(green.payload["model"], "suite/green");
    assert_eq!(green.badge.as_deref(), Some("suite"));
}

fn model_host() -> FakeHost {
    FakeHost {
        providers: Mutex::new(json!({
            "providers": [{
                "id": "fixture",
                "label": "Fixture",
                "protocol": "local",
                "default_base_url": "",
                "key_source": "stored",
                "models": ["first", "second"],
                "model_labels": {"first": "First", "second": "Second"},
                "model_reasoning_levels": {"first": ["high"], "second": ["low"]},
                "model_vision": {"first": true, "second": false}
            }],
            "active_provider_id": "fixture",
            "active_model": "second",
            "active_reasoning_levels": ["low"],
            "ready": true
        })),
        runtimes: Mutex::new(runtimes(true)),
        ..FakeHost::default()
    }
}

#[test]
fn model_and_reasoning_are_bound_to_the_original_thread_and_new_default() {
    let host = model_host();
    host.seed_studio(json!({"selected_session_id": "a"}));
    assert!(
        action(
            &host,
            "set_model",
            json!({"provider_id":"fixture","model":"first"})
        )
        .ok
    );
    assert!(action(&host, "set_reasoning", json!({"reasoning_effort":"high"})).ok);
    assert!(
        action(
            &host,
            "set_model",
            json!({
                "session_id":"b","provider_id":"fixture","model":"second","reasoning_effort":"low"
            })
        )
        .ok
    );
    assert_eq!(host.providers()["active_model"], "second");
    let tree = render(&host);
    assert_model_trigger(&tree, "First", Some("High"));
    assert!(tree.contains("composer-thread-a"));
    assert!(tree.contains("reasoning-level-high"));
    assert!(!tree.contains("reasoning-level-low"));
    assert!(tree.contains("Attach images only"));
    let resolved = block_on(crate::providers::resolve(&host));
    assert_eq!(resolved.config.model, "first");
}

#[test]
fn native_reasoning_value_is_bound_to_the_thread_and_resolved() {
    let host = model_host();
    {
        let mut providers = host.providers.lock().unwrap_or_else(|e| e.into_inner());
        providers["providers"][0]["model_reasoning_options"] = json!({
            "first": [{ "value": "turbo", "label": "Max Harness" }]
        });
        providers["active_reasoning_options"] =
            json!([{ "value": "turbo", "label": "Max Harness" }]);
    }
    host.seed_studio(json!({"selected_session_id": "a"}));
    assert!(
        action(
            &host,
            "set_model",
            json!({"provider_id":"fixture","model":"first"})
        )
        .ok
    );
    assert!(
        action(
            &host,
            "set_reasoning",
            json!({"reasoning_effort": null, "reasoning_effort_value": "turbo"})
        )
        .ok
    );
    let stored = host.store.lock().expect("store")[&("thread_model".into(), "a".into())].clone();
    assert_eq!(stored["reasoning_effort_value"], "turbo");
    assert_model_trigger(&render(&host), "First", Some("Max Harness"));
    let resolved = block_on(crate::providers::resolve(&host));
    assert_eq!(resolved.config.reasoning_effort_value.as_deref(), Some("turbo"));
}

#[test]
fn auto_clears_the_last_default_without_rewriting_other_threads() {
    let host = model_host();
    host.seed_studio(json!({"selected_session_id": "a"}));
    assert!(
        action(
            &host,
            "set_model",
            json!({"provider_id":"fixture","model":"first"})
        )
        .ok
    );
    assert!(
        action(
            &host,
            "set_model",
            json!({
                "session_id":"b","provider_id":"fixture","model":"second","reasoning_effort":"low"
            })
        )
        .ok
    );
    assert!(action(&host, "set_reasoning", json!({"reasoning_effort":null})).ok);
    assert_eq!(host.providers()["active_model"], "first");
    assert!(host.providers()["active_reasoning_effort"].is_null());
    host.seed_studio(json!({"selected_session_id":"b"}));
    assert_model_trigger(&render(&host), "Second", Some("Low"));
    assert_eq!(
        host.store.lock().expect("store")[&("thread_model".into(), "a".into())],
        json!({"provider_id":"fixture","model":"first","reasoning_effort":null})
    );
    host.seed_studio(json!({}));
    assert!(render(&host).contains("composer-draft"));
    assert!(
        action(
            &host,
            "set_model",
            json!({"provider_id":"fixture","model":"second"})
        )
        .ok
    );
    assert!(render(&host).contains("Second"));
    host.seed_studio(json!({"selected_session_id":"a"}));
    assert_eq!(
        block_on(crate::providers::resolve(&host)).config.model,
        "first"
    );
    assert!(
        block_on(crate::providers::load_thread_model(&host, "other"))
            .expect("read")
            .is_none()
    );
}

#[test]
fn disconnected_composer_routes_setup_and_workspaces_without_submitting() {
    let host = FakeHost::default();
    let tree = render(&host);
    assert!(tree.contains("Connect a model"));
    assert!(tree.contains(r#""tab":"agents","view":"settings""#));
    assert!(tree.contains(r#""tab":"workspaces","view":"settings""#));
    assert!(!tree.contains("conv-send"));
    assert!(!tree.contains("composer-model-dd"));
    assert!(!tree.contains("@ for files"));
    assert!(!tree.contains("/ for commands"));
    assert!(tree.contains("0% context"));
}

#[test]
fn mentions_follow_file_sources_and_running_turn_keeps_context() {
    let host = model_host();
    *host.projects.lock().expect("projects") = projects();
    *host.project_files.lock().expect("files") = json!({"entries":[
        {"path":"notes.md","size_bytes":10,"is_dir":false},
        {"path":"src","size_bytes":0,"is_dir":true}
    ]});
    let tree = render(&host);
    assert!(tree.contains("@ for files"));
    assert!(tree.contains("@notes.md "));
    assert!(!tree.contains("@src "));
    host.seed_studio(json!({"selected_session_id":"active"}));
    *host.running.lock().expect("running") = true;
    let tree = render(&host);
    assert!(tree.contains("Enter steers · Tab queues…"));
    assert!(tree.contains("conv-stop"));
    assert!(tree.contains("0% context"));
    assert!(!tree.contains("Enter to send"));
}

#[test]
fn malformed_uploads_and_non_images_never_send_a_partial_message() {
    let host = model_host();
    for payload in [
        json!({"text":"review","attachments":[{"name":"missing-id"}]}),
        json!({"text":"review","images":[{"id":"bad","name":"doc","mime_type":"text/plain",
            "size_bytes":3,"data_base64":"AAAA"}]}),
    ] {
        let result = action(&host, "send_prompt", payload);
        assert!(!result.ok);
        assert!(result.message.is_some());
    }
    assert!(host.runtime_turns.lock().expect("turns").is_empty());
}

#[test]
fn unavailable_thread_provider_never_borrows_default_capabilities() {
    let host = model_host();
    host.seed_studio(json!({"selected_session_id":"existing"}));
    block_on(crate::providers::save_thread_model(
        &host,
        "existing",
        &crate::providers::ThreadModel {
            provider_id: "absent".to_owned(),
            model: "first".to_owned(),
            reasoning_effort: None,
            reasoning_effort_value: None,
        },
    ))
    .expect("save");
    let view = block_on(crate::providers::load(&host));
    assert_eq!(view.state.active_provider_id, "absent");
    assert_eq!(view.state.active_model, "first");
    assert!(!view.state.ready);
    assert!(!view.state.active_supports_vision);
    assert!(view.state.active_reasoning_levels.is_empty());
    let tree = render(&host);
    assert!(!tree.contains("conv-send"));
    assert!(tree.contains("composer-model-dd"));
    assert!(tree.contains("Connect a model"));
}

#[test]
fn legacy_threads_follow_the_default_until_selected_and_draft_actions_stay_unscoped() {
    let host = model_host();
    host.seed_studio(json!({"selected_session_id":"existing"}));
    assert!(
        action(
            &host,
            "set_model",
            json!({
                "session_id":null,"provider_id":"fixture","model":"first"
            })
        )
        .ok
    );
    assert!(
        block_on(crate::providers::load_thread_model(&host, "existing"))
            .expect("read")
            .is_none()
    );
    assert_eq!(
        block_on(crate::providers::load(&host))
            .state
            .active_model,
        "first"
    );
    assert!(action(&host, "set_reasoning", json!({"reasoning_effort":"high"})).ok);
    let previous = block_on(crate::providers::load_thread_model(&host, "existing")).expect("read");
    assert_eq!(previous.expect("selection").model, "first");
}

#[test]
fn header_holds_candidate_until_confirmed_and_yields_to_manual_changes() {
    let host = FakeHost::default();
    host.seed_studio(json!({"selected_session_id":"sess-1"}));
    host.create_session(json!({"id":"sess-1","title":"Fresh title"}))
        .unwrap();
    host.sessions.lock().unwrap()[0].title_source = nacho_contracts::session::TitleSource::Auto;
    host.events.lock().unwrap().insert(
        "sess-1".into(),
        vec![tool_event(1, "user_message", json!({"content":"hi"}))],
    );
    *host.activity.lock().unwrap() = json!({"sessions":{"sess-1":{
        "token":"abc","phase":"generating","original_title":"Old title",
        "candidate_title":"Fresh title","expires_at_ms":9999999999999_u64
    }}});
    let tree = render(&host);
    assert!(tree.contains("header-title-sess-1") && tree.contains("Old title"));
    assert!(tree.contains("tint_pulse") && !tree.contains("Fresh title"));
    host.activity.lock().unwrap()["sessions"]["sess-1"]["phase"] = json!("applied");
    let tree = render(&host);
    assert!(tree.contains("Fresh title") && tree.contains("tint_rise"));
    assert_eq!(tree.matches("text_motion").count(), 1);
    host.sessions.lock().unwrap()[0].title_source = nacho_contracts::session::TitleSource::Manual;
    let tree = render(&host);
    assert!(tree.contains("header-title-sess-1") && !tree.contains("text_motion"));
}

#[test]
fn title_and_followup_events_invalidate_other_wasm_instances_stream_keys() {
    use crate::generation::{frame_updated, load_action_gen};
    let host = FakeHost::default();
    let mut cache = seeded_conversation_cache();
    let (version, _, frame) = cache.cached_tail_plan().unwrap();
    let key = || crate::cache::StreamFastKey {
        studio_fp: 42,
        events_fp: (10, 99),
        action_gen: block_on(load_action_gen(&host)),
        has_pending: false,
        subagents_fp: 0,
    };
    cache.store_fast_frame(version, Some(frame), Some(key()));
    assert!(!block_on(frame_updated(&host, br#"{"kind":"stream"}"#)));
    assert!(
        cache
            .matching_fast_frame(Some("sess-active"), key())
            .is_some()
    );
    for event in [
        json!({"kind":"session_title","session_id":"sess-active"}),
        json!({"action":"followups","session_id":"sess-active"}),
    ] {
        let before = key();
        assert!(block_on(frame_updated(&host, event.to_string().as_bytes())));
        assert_ne!(before, key());
        assert!(cache.matching_fast_frame(Some("sess-active"), key()).is_none());
    }
}

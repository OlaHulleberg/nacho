use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Mutex;

use nacho_contracts::agent::{LoopPhase, RunTurnReq, TurnRes};
use nacho_contracts::runtime::{
    GetThreadRuntimeReq, ListRuntimesRes, RuntimeReadiness, RuntimeTarget, SetDefaultRuntimeReq,
    SetThreadRuntimeReq, ThreadRuntimeRes,
};
use nacho_contracts::services;
use nacho_contracts::session::{
    CreateSessionReq, ForkSessionReq, SessionEvent, SessionKind, SessionMeta,
};
use nacho_contracts::storage::{KvGetReq, KvPutReq};
use nacho_contracts::ui::UiActionRes;
use serde_json::{Value, json};

use crate::api;
use crate::chat::RENDER_LOCK;
use crate::host::{Host, HostError, HostFuture};
use crate::manifest::SERVICE;

mod activity;
mod followups;
mod history;
mod inherited_model;
mod remote;

#[derive(Default)]
struct FakeHost {
    events_cache: crate::chat::EventsCache,
    voice: Option<Value>,
    activity: Mutex<Value>,
    store: Mutex<BTreeMap<(String, String), Value>>,
    sessions: Mutex<Vec<SessionMeta>>,
    events: Mutex<BTreeMap<String, Vec<SessionEvent>>>,
    checkpoint: Option<Value>,
    history_fault: Mutex<Option<usize>>,
    tail_paging: Mutex<bool>,
    page_requests: Mutex<Vec<(u64, Option<usize>)>>,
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
    turn_detail: Option<String>,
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
            (services::SESSION, method) => self.handle_session(method, input),
            (services::STORAGE, "log_tail") => self.log_tail(input),
            (services::FILE_STORE, _) => Self::file_store(method, input),
            (services::WORKSPACE, "snapshot") => Ok(json!({ "files": {} })),
            (services::KERNEL_CONTROL, "status") => Ok(self.kernel()),
            (services::KERNEL_CONTROL, "enable_plugin") => Ok(json!({ "enabled": true })),
            (services::KERNEL_CONTROL, "disable_plugin") => Ok(json!({ "disabled": true })),
            (services::KERNEL_CONTROL, "unload_plugin") => Ok(json!({ "unloaded": true })),
            (services::KERNEL_CONTROL, "load_plugin_file") => Ok(json!({ "plugin_id": "custom.tool", "reloaded": false })),
            (services::PROVIDERS, method) => self.handle_providers(method, input),
            (services::PROJECTS, "list_files") => Ok(self.project_files.lock().unwrap_or_else(|e| e.into_inner()).clone()),
            (services::PROJECTS, "list") => Ok(self.projects()),
            (services::PROJECTS, "register") => Self::register_project(input),
            (services::PROJECTS, "git_status") => Ok(self.git_status()),
            (services::PROJECTS, "bind_session") => self.bind(input),
            (services::PROJECTS, _) => Ok(Value::Null),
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

    fn handle_session(&self, method: &str, input: Value) -> Result<Value, HostError> {
        match method {
            "list_sessions" => Ok(json!({ "sessions": self.sessions() })),
            "get_session" => Ok(self.get_session(&input)),
            "create_session" => self.create_session(input),
            "fork_session" => self.fork_session(input),
            "get_events" => self.get_events(input),
            "get_checkpoint" => Ok(json!({ "checkpoint": self.checkpoint })),
            _ => Err(HostError::new("unknown", format!("unknown session call {method}"))),
        }
    }

    fn file_store(method: &str, input: Value) -> Result<Value, HostError> {
        match method {
            "get_meta" => Ok(json!({
                "id":input["id"], "name":"upload.png", "mime_type":"image/png",
                "size_bytes":4, "scope_id":"uploads", "created_at_ms":0
            })),
            "read_bytes" => Ok(json!({"size_bytes":4,"bytes_base64":"YWJjZA=="})),
            _ => Err(HostError::new("unknown", "unknown file method")),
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
                    state["active_service_tier"] = input["service_tier"].clone();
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
        let mut list = self.followups_read(input.clone())?;
        if input["op"]["op"] == "take" {
            let items = list["items"]
                .as_array_mut()
                .ok_or_else(|| HostError::new("invalid", "Missing items"))?;
            let index = items
                .iter()
                .position(|item| item["id"] == input["op"]["id"])
                .ok_or_else(|| HostError::new("not_found", "Missing message"))?;
            if items[index]["delivery"] == "sending" {
                return Err(HostError::new("already_sent", "Already sent"));
            }
            let item = items.remove(index);
            *self
                .followups_list
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = list.clone();
            list["item_id"] = item["id"].clone();
            list["removed"] = item;
            return Ok(list);
        }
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
                Ok(json!({ "session_id": "", "running": running, "step": 1, "detail": self.turn_detail }))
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

    fn get_session(&self, input: &Value) -> Value {
        let id = input["id"].as_str().unwrap_or_default();
        let session = self.sessions().into_iter().find(|s| s.id == id);
        json!({ "session": session })
    }

    fn log_tail(&self, input: Value) -> Result<Value, HostError> {
        let query: nacho_contracts::storage::LogTailQuery = decode(input)?;
        let req = query.tail;
        let id = req.stream.strip_prefix("session:").unwrap_or_default();
        let events = self.events.lock().unwrap_or_else(|err| err.into_inner());
        let entries: Vec<_> = events.get(id).and_then(|log| log.last())
            .map(|e| if query.sequence_only {
                json!({"seq":e.seq, "data":null})
            } else {
                json!({"seq":e.seq, "data":{"kind":e.kind,"payload":e.payload}})
            })
            .into_iter().collect();
        Ok(json!({"entries":entries}))
    }

    fn get_events(&self, input: Value) -> Result<Value, HostError> {
        let query: nacho_contracts::session::GetEventsQuery = decode(input)?;
        let request = query.req;
        self.page_requests.lock().unwrap_or_else(|err| err.into_inner())
            .push((request.after_seq, request.limit));
        let limit = request.limit.unwrap_or(usize::MAX);
        let fault = *self.history_fault.lock().unwrap_or_else(|err| err.into_inner());
        if fault == Some(0) {
            return Ok(json!({"malformed": true}));
        }
        if fault.is_some_and(|cap| limit > cap) {
            return Err(HostError::new("size", "response too large"));
        }
        let log = self.events.lock().unwrap_or_else(|error| error.into_inner());
        let tail_paging = *self.tail_paging.lock().unwrap_or_else(|err| err.into_inner());
        let events: Vec<_> = if tail_paging && let Some(before) = query.before_seq {
            let mut filtered: Vec<_> = log
                .get(&request.session_id)
                .into_iter()
                .flatten()
                .filter(|e| e.seq > request.after_seq && e.seq < before)
                .collect();
            let start = filtered.len().saturating_sub(limit);
            filtered.drain(..start);
            filtered
        } else {
            log.get(&request.session_id)
                .into_iter()
                .flatten()
                .filter(|e| e.seq > request.after_seq)
                .take(limit)
                .collect()
        };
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
                "service_tier": if input.is_null() { &state["active_service_tier"] } else { &input["service_tier"] },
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

    fn register_project(input: Value) -> Result<Value, HostError> {
        assert_eq!(input["path"], "");
        if input["remote_url"] != "org/demo" {
            return Err(HostError::new("invalid_repo", "Invalid repository"));
        }
        Ok(json!({"id":"demo","name":"demo","root_path":"","remote_url":"host/org/demo"}))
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
            stop: None,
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
    fn events_cache(&self) -> &crate::chat::EventsCache {
        &self.events_cache
    }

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

mod commands;

fn tool_event(seq: u64, kind: &str, payload: Value) -> SessionEvent {
    SessionEvent {
        seq,
        session_id: "sess-tools".to_owned(),
        kind: kind.to_owned(),
        payload,
    }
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
        vec![SessionEvent {
            session_id: turns[0].session_id.clone(),
            ..tool_event(1, "user_message", json!({
                "content": "See [Image: shot.png; ref=img_1]", "images": [image]
            }))
        }],
    );
    let _guard = RENDER_LOCK.lock().expect("render lock");
    let tree = render(&vision_host);
    assert!(tree.contains("\"type\":\"image_gallery\""));
    assert!(tree.contains("See [shot.png]"));
}

#[test]
fn submit_repository_without_local_services_and_clear_errors() {
    let host = FakeHost::default();
    let submit = |payload| action(&host, "submit_workspace_repo", payload);
    let result = submit(json!({"field_id":"workspace_repo-0","value":"bad"}));
    assert_eq!(result.data["added"], false);
    let studio = block_on(crate::state::load(&host)).unwrap();
    assert_eq!(
        studio.preferences["workspace_repo_error"],
        "Invalid repository"
    );
    let payload = json!({"fields":{"workspace_repo-0":" org/demo "}});
    assert_eq!(submit(payload.clone()).data["project_id"], "demo");
    assert!(!submit(payload).ok);
    let studio = block_on(crate::state::load(&host)).unwrap();
    assert_eq!(studio.preferences["workspace_repo_revision"], 1);
    assert!(!studio.preferences.contains_key("workspace_repo_error"));
    assert!(
        !host.calls.lock().unwrap().iter().any(|call| {
            call.starts_with(services::ENV) || call.starts_with(services::FS_LOCAL)
        })
    );
}

fn repository_host() -> FakeHost {
    let mut list = projects();
    let project = &mut list["projects"][0];
    project["root_path"] = json!("");
    project["remote_url"] = json!("ssh://host/org/demo.git");
    FakeHost {
        projects: Mutex::new(list),
        providers: Mutex::new(provider_state(true)),
        runtimes: Mutex::new(runtimes(true)),
        ..FakeHost::default()
    }
}

#[test]
fn repository_threads_pair_by_capability_without_changing_default() {
    let host = repository_host();
    host.runtimes.lock().unwrap().runtimes[1]
        .capabilities
        .push(nacho_contracts::runtime::CAPABILITY_REMOTE_WORKSPACE.into());
    let mut view = block_on(crate::runtime::view(&host, None));
    let projects = block_on(crate::projects::load(&host, None));
    crate::runtime::reconcile_for_project(&mut view, projects.active.as_ref());
    assert_eq!(view.active.id, "remote");
    let result = action(&host, "send_prompt", json!({"text":"hello"}));
    assert!(result.ok, "{:?}", result.message);
    assert_eq!(host.runtime_sets.lock().unwrap()[0].runtime_id, "remote");
    assert_eq!(host.bindings.lock().unwrap()[0]["project_id"], "nacho");
    assert_eq!(host.runtimes().default_runtime_id, "local");
}

#[test]
fn unavailable_workspace_or_missing_capability_prevents_session_creation() {
    let host = repository_host();
    host.runtimes.lock().unwrap().default_runtime_id = "remote".into();
    assert!(!action(&host, "set_runtime", json!({"runtime_id":"local"})).ok);
    assert_eq!(host.runtimes().default_runtime_id, "remote");
    for message in ["Remote runtime required", "another device"] {
        let result = action(&host, "send_prompt", json!({"text":"hello"}));
        assert!(!result.ok);
        assert!(result.message.unwrap().contains(message));
        assert!(host.sessions.lock().unwrap().is_empty());
        assert!(host.runtime_turns.lock().unwrap().is_empty());
        host.projects.lock().unwrap()["projects"][0]["remote_url"] = Value::Null;
    }
}

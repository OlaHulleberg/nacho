use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::sync::Mutex;

use nacho_contracts::projects::{ListProjectsRes, ProjectSessionReq};
use nacho_contracts::runtime::{ListRuntimesRes, SetThreadRuntimeReq};
use nacho_contracts::services;
use nacho_contracts::session::{
    CreateSessionReq, DeleteSessionReq, SessionKind, SessionMeta, SetArchivedReq,
};
use nacho_contracts::storage::{KvGetReq, KvPutReq};
use nacho_contracts::timer::ScheduleTimerReq;
use nacho_contracts::tools::TurnStatusReq;
use nacho_contracts::ui::UiActionRes;
use serde_json::{Value, json};

use crate::api;
use crate::host::{Host, HostError, HostFuture};
use crate::manifest::SERVICE;

mod drawer;
mod order;
mod pins;

#[derive(Default)]
struct FakeHost {
    now_ms: Mutex<u64>,
    timers: Mutex<BTreeMap<String, ScheduleTimerReq>>,
    activity: Value,
    store: Mutex<BTreeMap<(String, String), Value>>,
    sessions: Mutex<Vec<SessionMeta>>,
    running: Mutex<BTreeSet<String>>,
    remote_running: Mutex<BTreeSet<String>>,
    projects: Mutex<ListProjectsRes>,
    runtimes: Mutex<Option<ListRuntimesRes>>,
    accounts: Mutex<Option<Value>>,
    shell_views: Mutex<Vec<Value>>,
    updates: u64,
    assignments: Mutex<BTreeMap<String, String>>,
    project_assignments: Mutex<BTreeMap<String, String>>,
    bindings: Mutex<Vec<ProjectSessionReq>>,
    runtime_sets: Mutex<Vec<SetThreadRuntimeReq>>,
    provider_state: Mutex<Option<Value>>,
    shortcuts: Mutex<Value>,
    calls: Mutex<Vec<String>>,
    emitted: Mutex<Vec<String>>,
}

impl FakeHost {
    fn handle(&self, service: &str, method: &str, input: Value) -> Result<Value, HostError> {
        match (service, method) {
            (services::THREAD_TITLES, "activity") => Ok(self.activity.clone()),
            (services::STORAGE, "kv_get") => self.kv_get(input),
            (services::STORAGE, "kv_put") => self.kv_put(input),
            (services::SESSION, _) => self.session(method, input),
            (services::TIMER, "schedule") => self.schedule_timer(input),
            (services::PROVIDERS, "get_state") => self.provider_state(),
            (services::STORAGE, "kv_list") if input["namespace"] == "thread_model" => {
                assert_eq!(input["prefix"], "");
                let store = self.store.lock().unwrap_or_else(|error| error.into_inner());
                let entries: Vec<_> = store
                    .iter()
                    .filter(|((ns, _), _)| ns == "thread_model")
                    .map(|((_, key), value)| json!({"key":key,"value":value}))
                    .collect();
                Ok(json!({"entries":entries}))
            }
            (services::RUNTIMES, "turn_status") if self.remote_mounted() => {
                self.remote_turn_status(&input)
            }
            (services::LOOP, "turn_status") => self.turn_status(input),
            (services::PROJECTS, "list") => self.list_projects(),
            (services::PROJECTS, "select") => self.select_project(input),
            (services::PROJECTS, "list_session_projects") => self.list_session_projects(),
            (services::PROJECTS, "bind_session") => self.bind_session(input),
            (services::RUNTIMES, "list") => self.runtime_list(),
            (services::RUNTIMES, "list_thread_runtimes") => self.list_thread_runtimes(),
            (services::RUNTIMES, "set_thread_runtime") => self.set_thread_runtime(input),
            (services::ACCOUNTS, "list") => Ok(self
                .accounts
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .clone()
                .unwrap_or_else(|| json!({ "accounts": [], "primary_id": null }))),
            ("service.ui.shell", "register_slot_provider") => Ok(Value::Null),
            ("service.ui.shell", "render_slot") => Ok(json!({ "nodes": [] })),
            ("service.ui.shell", "list_extensions") => {
                let views = self
                    .shell_views
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .clone();
                Ok(json!({ "views": views }))
            }
            (services::PLUGIN_REPOS, "get_state") => Ok(json!({"updates_available": self.updates})),
            (services::UI, "register_keybindings") => {
                *self
                    .shortcuts
                    .lock()
                    .unwrap_or_else(|error| error.into_inner()) = input;
                Ok(Value::Null)
            }
            _ => Err(HostError::new("unknown", "unknown call")),
        }
    }

    fn schedule_timer(&self, input: Value) -> Result<Value, HostError> {
        let timer: ScheduleTimerReq = decode(input)?;
        let id = timer.timer_id.clone().unwrap_or_default();
        self.timers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, timer);
        Ok(Value::Null)
    }

    fn provider_state(&self) -> Result<Value, HostError> {
        self.provider_state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
            .ok_or(HostError::new("missing", "providers"))
    }

    fn remote_mounted(&self) -> bool {
        !self
            .remote_running
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .is_empty()
    }

    fn remote_turn_status(&self, input: &Value) -> Result<Value, HostError> {
        let running = self
            .remote_running
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .contains(input["session_id"].as_str().unwrap_or_default());
        Ok(json!({ "session_id": input["session_id"], "running": running, "step": 0 }))
    }

    fn turn_status(&self, input: Value) -> Result<Value, HostError> {
        let request: TurnStatusReq = decode(input)?;
        let running = self
            .running
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .contains(&request.session_id);
        Ok(json!({
            "session_id": request.session_id,
            "running": running,
            "step": 0,
            "detail": null
        }))
    }

    fn kv_get(&self, input: Value) -> Result<Value, HostError> {
        let request: KvGetReq = decode(input)?;
        let store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        let value = store.get(&(request.namespace, request.key)).cloned();
        Ok(json!({ "value": value }))
    }

    fn kv_put(&self, input: Value) -> Result<Value, HostError> {
        let request: KvPutReq = decode(input)?;
        self.store
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert((request.namespace, request.key), request.value);
        Ok(Value::Null)
    }

    fn session(&self, method: &str, input: Value) -> Result<Value, HostError> {
        match method {
            "list_sessions" => self.list_sessions(),
            "get_session" => {
                let sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
                let session = sessions.iter().find(|s| input["id"] == s.id);
                Ok(json!({"session": session}))
            }
            "create_session" => self.create_session(input),
            "delete_session" => self.delete_session(input),
            "set_archived" => self.set_archived(input),
            _ => Err(HostError::new("unknown", "unknown session call")),
        }
    }

    fn list_sessions(&self) -> Result<Value, HostError> {
        let sessions = self
            .sessions
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        Ok(json!({ "sessions": sessions }))
    }

    fn create_session(&self, input: Value) -> Result<Value, HostError> {
        let request: CreateSessionReq = decode(input)?;
        let mut sessions = self
            .sessions
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let ts = sessions
            .iter()
            .map(SessionMeta::sort_timestamp_ms)
            .max()
            .unwrap_or(0)
            + 1;
        let meta = SessionMeta {
            id: request.id,
            title: request.title,
            title_source: Default::default(),
            parent_session_id: None,
            forked_from_seq: None,
            kind: SessionKind::Thread,
            archived: false,
            created_at_ms: ts,
            updated_at_ms: ts,
        };
        sessions.push(meta.clone());
        Ok(json!(meta))
    }

    fn delete_session(&self, input: Value) -> Result<Value, HostError> {
        let request: DeleteSessionReq = decode(input)?;
        self.sessions
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .retain(|meta| meta.id != request.id);
        Ok(Value::Null)
    }

    fn set_archived(&self, input: Value) -> Result<Value, HostError> {
        let request: SetArchivedReq = decode(input)?;
        let mut sessions = self
            .sessions
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(meta) = sessions.iter_mut().find(|m| m.id == request.id) {
            meta.archived = request.archived;
        }
        Ok(Value::Null)
    }

    fn list_projects(&self) -> Result<Value, HostError> {
        let list = self
            .projects
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        Ok(json!(list))
    }

    fn list_session_projects(&self) -> Result<Value, HostError> {
        let assignments = self
            .project_assignments
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        Ok(json!({ "assignments": assignments }))
    }

    fn select_project(&self, input: Value) -> Result<Value, HostError> {
        let project_id = input["project_id"]
            .as_str()
            .map(str::trim)
            .unwrap_or_default();
        let mut projects = self
            .projects
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        projects.active_project_id = (!project_id.is_empty()).then(|| project_id.to_owned());
        Ok(Value::Null)
    }

    fn bind_session(&self, input: Value) -> Result<Value, HostError> {
        let request: ProjectSessionReq = decode(input)?;
        self.bindings
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(request);
        Ok(Value::Null)
    }

    fn set_thread_runtime(&self, input: Value) -> Result<Value, HostError> {
        let request: SetThreadRuntimeReq = decode(input)?;
        self.runtime_sets
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(request);
        Ok(Value::Null)
    }

    fn seed_session(&self, id: &str, title: &str, parent: Option<&str>) {
        self.sessions
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(SessionMeta {
                id: id.to_owned(),
                title: title.to_owned(),
                title_source: Default::default(),
                parent_session_id: parent.map(str::to_owned),
                forked_from_seq: parent.map(|_| 1),
                kind: if parent.is_some() {
                    SessionKind::Fork
                } else {
                    SessionKind::Thread
                },
                archived: false,
                created_at_ms: 0,
                updated_at_ms: 0,
            });
    }

    fn runtime_list(&self) -> Result<Value, HostError> {
        let runtimes = self
            .runtimes
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        runtimes.map_or_else(
            || Err(HostError::new("unknown", "unknown call")),
            |list| Ok(json!(list)),
        )
    }

    fn list_thread_runtimes(&self) -> Result<Value, HostError> {
        if self
            .runtimes
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .is_none()
        {
            return Err(HostError::new("unknown", "unknown call"));
        }
        let assignments = self
            .assignments
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        Ok(json!({ "assignments": assignments }))
    }
}

impl Host for FakeHost {
    fn now_ms(&self) -> u64 {
        *self.now_ms.lock().unwrap_or_else(|e| e.into_inner())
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
        let result = self.handle(service, method, input);
        Box::pin(async move { result })
    }

    fn emit<'a>(&'a self, topic: &'a str, _data: Value) -> HostFuture<'a, Result<(), HostError>> {
        self.emitted
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(topic.to_owned());
        Box::pin(async { Ok(()) })
    }
}

pub(crate) fn block_on<F: Future>(future: F) -> F::Output {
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
    let value = block_on(api::dispatch(host, SERVICE, "render_ui", Value::Null)).unwrap();
    value.to_string()
}

fn tree(host: &FakeHost) -> Value {
    serde_json::from_str::<Value>(&render(host)).unwrap_or_default()["root"].take()
}

fn find<'a>(root: &'a Value, id: &str) -> Option<&'a Value> {
    if root["id"] == id {
        return Some(root);
    }
    root["children"]
        .as_array()?
        .iter()
        .find_map(|child| find(child, id))
}

#[allow(clippy::unwrap_used)]
fn action(host: &FakeHost, action_id: &str, payload: Value) -> UiActionRes {
    let request = json!({
        "surface_id": "left-rail",
        "plugin_id": "nacho.ui.sidebar",
        "service": SERVICE,
        "action_id": action_id,
        "payload": payload,
    });
    let value = block_on(api::dispatch(host, SERVICE, "ui_action", request)).unwrap();
    serde_json::from_value(value).unwrap()
}

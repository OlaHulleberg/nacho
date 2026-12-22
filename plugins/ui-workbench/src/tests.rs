use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Mutex;

use nacho_contracts::projects::{GetSessionProjectReq, SessionProjectRes};
use nacho_contracts::services;
use nacho_contracts::storage::{KvGetReq, KvPutReq};
use nacho_contracts::ui::UiActionRes;
use serde_json::{Value, json};

use crate::api;
use crate::host::{Host, HostError, HostFuture};
use crate::manifest::SERVICE;

mod drawer;

#[derive(Default)]
struct FakeHost {
    store: Mutex<BTreeMap<(String, String), Value>>,
    projects: Mutex<Value>,
    status: Mutex<Value>,
    diff: Mutex<Value>,
    files: Mutex<Value>,
    contents: Mutex<BTreeMap<String, String>>,
    snapshot: Mutex<Value>,
    compute: Mutex<Value>,
    remote_status: Mutex<Value>,
    remote_running: Mutex<Vec<String>>,
    calls: Mutex<Vec<String>>,
    emitted: Mutex<Vec<(String, Value)>>,
    timers: Mutex<Vec<Value>>,
    timer_enabled: bool,
    parallel_enabled: bool,
    responses: BTreeMap<String, Value>,
}

impl FakeHost {
    fn handle(&self, service: &str, method: &str, input: Value) -> Result<Value, HostError> {
        if let Some(response) = self.responses.get(&format!("{service}.{method}")) {
            return Ok(response.clone());
        }
        match (service, method) {
            (services::STORAGE, "kv_get") => self.kv_get(input),
            (services::STORAGE, "kv_put") => self.kv_put(input),
            (services::STORAGE, "kv_compare_put") => self.kv_compare_put(input),
            (services::PROJECTS, "list") => Ok(self.get(&self.projects)),
            (services::PROJECTS, "get_session_project") => self.session_project(input),
            (services::PROJECTS, "git_status") => self.git_status(input),
            (services::PROJECTS, "git_diff") => self.git_diff(input),
            (services::PROJECTS, "list_files") => self.list_files(input),
            (services::PROJECTS, "read_file") => self.read_file(input),
            (services::WORKSPACE, "snapshot") => Ok(self.get(&self.snapshot)),
            (services::SESSION, "list_sessions") => Ok(json!({
                "sessions": [
                    { "id": "sess-1", "title": "Root thread", "parent_session_id": null, "forked_from_seq": null },
                    { "id": "sess-2", "title": "Running worker", "parent_session_id": "sess-1", "forked_from_seq": 4, "kind": "subagent" },
                    { "id": "sess-4", "title": "Finished worker", "parent_session_id": "sess-1", "forked_from_seq": 5, "kind": "subagent" },
                    { "id": "sess-3", "title": "Earlier run", "parent_session_id": null, "forked_from_seq": null }
                ]
            })),
            (services::RUNTIMES, "turn_status") if self.remote_mounted() => {
                let running = self
                    .remote_running
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .contains(&input["session_id"].as_str().unwrap_or_default().to_owned());
                Ok(json!({ "session_id": input["session_id"], "running": running, "step": 0 }))
            }
            (services::RUNTIMES, "turn_status") => Err(HostError::new(
                "service_not_found",
                "service 'service.runtimes' not found",
            )),
            (services::LOOP, "turn_status") => {
                let running = input["session_id"] == "sess-2";
                Ok(json!({ "session_id": input["session_id"], "running": running, "step": 1 }))
            }
            ("service.ui.shell", "register_slot_provider") => Ok(Value::Null),
            ("service.ui.shell", "list_extensions") => Ok(json!({ "drawer_tabs": [] })),
            ("service.ui.shell", "render_slot") => Ok(json!({ "nodes": [] })),
            (services::RUNTIMES, "compute_status") => Ok(self.get(&self.compute)),
            (services::RUNTIMES, "sleep_compute") => Ok(json!({
                "session_id": input["session_id"],
                "runtime_id": "remote",
                "state": "sleeping",
                "can_sleep": false,
                "can_pull_changes": true
            })),
            (services::RUNTIMES, "remote_git_status") => Ok(self.get(&self.remote_status)),
            (services::RUNTIMES, "pull_changes") => Ok(json!({
                "applied_files": ["src/main.rs"],
                "deleted_files": [],
                "message": "Pulled 1 modified file"
            })),
            (services::TIMER, "schedule" | "cancel_owner")
            | (services::KERNEL_CONTROL, "call_parallel") => self.handle_infra(service, method, input),
            _ => Err(HostError::new("unknown", "unknown call")),
        }
    }

    fn handle_infra(&self, service: &str, method: &str, input: Value) -> Result<Value, HostError> {
        match (service, method) {
            (services::TIMER, "schedule") if self.timer_enabled => {
                self.timers
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .push(input);
                Ok(json!({ "timer_id": "t", "delay_ms": 10 }))
            }
            (services::TIMER, "cancel_owner") if self.timer_enabled => {
                self.timers
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .clear();
                Ok(json!({ "cancelled": 0 }))
            }
            (services::KERNEL_CONTROL, "call_parallel") if self.parallel_enabled => {
                let calls: Vec<nacho_contracts::protocol::ParallelCall> = decode(input)?;
                let mut out = Vec::with_capacity(calls.len());
                for call in calls {
                    self.calls
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .push(format!("{}.{}", call.service, call.method));
                    let res = self
                        .handle(&call.service, &call.method, call.input)
                        .map_err(|err| err.message);
                    out.push(res);
                }
                Ok(json!(out))
            }
            _ => Err(HostError::new("unknown", "unknown call")),
        }
    }

    fn remote_mounted(&self) -> bool {
        !self
            .remote_running
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .is_empty()
    }

    fn get(&self, cell: &Mutex<Value>) -> Value {
        cell.lock().unwrap_or_else(|error| error.into_inner()).clone()
    }

    fn kv_get(&self, input: Value) -> Result<Value, HostError> {
        let request: KvGetReq = decode(input)?;
        let store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        let value = store.get(&(request.namespace, request.key)).cloned();
        Ok(json!({ "value": value }))
    }

    fn kv_compare_put(&self, input: Value) -> Result<Value, HostError> {
        if self.studio() != input["expected"] {
            return Ok(json!(false));
        }
        self.kv_put(input)?;
        Ok(json!(true))
    }

    fn kv_put(&self, input: Value) -> Result<Value, HostError> {
        let request: KvPutReq = decode(input)?;
        self.store
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert((request.namespace, request.key), request.value);
        Ok(Value::Null)
    }

    fn session_project(&self, input: Value) -> Result<Value, HostError> {
        let request: GetSessionProjectReq = decode(input)?;
        let list = self.get(&self.projects);
        let project = list["projects"]
            .as_array()
            .and_then(|projects| projects.first())
            .cloned();
        Ok(json!(SessionProjectRes {
            session_id: request.session_id,
            project: project.and_then(|value| serde_json::from_value(value).ok()),
        }))
    }

    fn git_status(&self, _input: Value) -> Result<Value, HostError> {
        Ok(self.get(&self.status))
    }

    fn git_diff(&self, _input: Value) -> Result<Value, HostError> {
        Ok(self.get(&self.diff))
    }

    fn list_files(&self, _input: Value) -> Result<Value, HostError> {
        Ok(self.get(&self.files))
    }

    fn read_file(&self, input: Value) -> Result<Value, HostError> {
        let path = input["path"].as_str().unwrap_or_default();
        let content = self
            .contents
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(path)
            .cloned()
            .unwrap_or_default();
        Ok(json!({
            "content": content,
            "total_lines": content.lines().count()
        }))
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
        let result = self.handle(service, method, input);
        Box::pin(async move { result })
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
        "surface_id": "right-drawer",
        "plugin_id": "nacho.ui.workbench",
        "service": SERVICE,
        "action_id": action_id,
        "payload": payload,
    });
    let value = block_on(api::dispatch(host, SERVICE, "ui_action", request)).unwrap();
    serde_json::from_value(value).unwrap()
}

fn project() -> Value {
    json!({
        "id": "nacho",
        "name": "nacho",
        "root_path": "/workspace/nacho",
        "git_branch": "main",
        "changed_count": 1
    })
}

fn projects() -> Value {
    json!({ "projects": [project()], "active_project_id": "nacho" })
}

fn status() -> Value {
    json!({
        "is_repo": true,
        "branch": "main",
        "files": [{
            "path": "src/main.rs",
            "status": "M",
            "additions": 12,
            "deletions": 3
        }],
        "total_additions": 12,
        "total_deletions": 3
    })
}

fn diff() -> Value {
    json!({
        "path": "src/main.rs",
        "additions": 1,
        "deletions": 1,
        "lines": [
            {"kind": "context", "line_no": 1, "text": "fn main() {"},
            {"kind": "add", "line_no": 2, "text": "    println!(\"hi\");"},
            {"kind": "remove", "line_no": 3, "text": "    old();"}
        ]
    })
}

fn file_entries() -> Value {
    json!({
        "entries": [
            {"path": "src/main.rs", "size_bytes": 120, "is_dir": false},
            {"path": "src", "size_bytes": 0, "is_dir": true}
        ]
    })
}

fn host() -> FakeHost {
    FakeHost {
        projects: Mutex::new(projects()),
        status: Mutex::new(status()),
        diff: Mutex::new(diff()),
        files: Mutex::new(file_entries()),
        contents: Mutex::new(BTreeMap::from([(
            "src/main.rs".to_owned(),
            "fn main() {\n    println!(\"hi\");\n}".to_owned(),
        )])),
        snapshot: Mutex::new(json!({"files": {}})),
        ..FakeHost::default()
    }
}

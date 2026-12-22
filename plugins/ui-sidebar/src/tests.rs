use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::sync::Mutex;

use nacho_contracts::projects::{ListProjectsRes, ProjectInfo, ProjectSessionReq};
use nacho_contracts::runtime::{
    ListRuntimesRes, RuntimeReadiness, RuntimeTarget, SetThreadRuntimeReq,
};
use nacho_contracts::services;
use nacho_contracts::session::{
    CreateSessionReq, DeleteSessionReq, SessionKind, SessionMeta, SetArchivedReq, SetTitleReq,
};
use nacho_contracts::storage::{KvGetReq, KvPutReq};
use nacho_contracts::timer::ScheduleTimerReq;
use nacho_contracts::tools::TurnStatusReq;
use nacho_contracts::topics;
use nacho_contracts::ui::{UiActionRes, UiSurface};
use serde_json::{Value, json};

use crate::api;
use crate::host::{Host, HostError, HostFuture};
use crate::manifest::SERVICE;

mod pins;
mod polish;
mod profile;
mod remote;
mod thread_card;
mod titles;

#[derive(Default)]
struct FakeHost {
    now_ms: Mutex<u64>,
    timers: Mutex<BTreeMap<String, ScheduleTimerReq>>,
    activity: Value,
    store: Mutex<BTreeMap<(String, String), Value>>,
    sessions: Mutex<Vec<SessionMeta>>,
    title_requests: Mutex<Vec<SetTitleReq>>,
    kernel_status: Option<Value>,
    regenerated: Mutex<Vec<Value>>,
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
            (services::KERNEL_CONTROL, "status") => self.status(),
            (services::THREAD_TITLES, "regenerate") => self.regenerate(input),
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

    fn mark_running(&self, id: &str) {
        self.running
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(id.to_owned());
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
            "set_title" => self.set_title(input),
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

    fn seed_project_assignment(&self, session_id: &str, project_id: &str) {
        self.project_assignments
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(session_id.to_owned(), project_id.to_owned());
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

    fn studio(&self) -> Value {
        self.store
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&("ui_state".to_owned(), "studio".to_owned()))
            .cloned()
            .unwrap_or(Value::Null)
    }

    fn select(&self, id: &str) {
        self.store
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(
                ("ui_state".to_owned(), "studio".to_owned()),
                json!({ "selected_session_id": id }),
            );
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

    fn seed_session_at(&self, id: &str, title: &str, created_at_ms: u64, updated_at_ms: u64) {
        self.sessions
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(SessionMeta {
                id: id.to_owned(),
                title: title.to_owned(),
                title_source: Default::default(),
                parent_session_id: None,
                forked_from_seq: None,
                kind: SessionKind::Thread,
                archived: false,
                created_at_ms,
                updated_at_ms,
            });
    }

    fn seed_archived_session_at(
        &self,
        id: &str,
        title: &str,
        created_at_ms: u64,
        updated_at_ms: u64,
    ) {
        self.sessions
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(SessionMeta {
                id: id.to_owned(),
                title: title.to_owned(),
                title_source: Default::default(),
                parent_session_id: None,
                forked_from_seq: None,
                kind: SessionKind::Thread,
                archived: true,
                created_at_ms,
                updated_at_ms,
            });
    }

    fn seed_subagent(&self, id: &str, title: &str, parent: &str) {
        self.sessions
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(SessionMeta {
                id: id.to_owned(),
                title: title.to_owned(),
                title_source: Default::default(),
                parent_session_id: Some(parent.to_owned()),
                forked_from_seq: None,
                kind: SessionKind::Subagent,
                archived: false,
                created_at_ms: 0,
                updated_at_ms: 0,
            });
    }

    fn seed_project(&self, branch: &str) {
        let project = ProjectInfo {
            id: "nacho".to_owned(),
            name: "nacho".to_owned(),
            root_path: "/workspace/nacho".to_owned(),
            remote_url: None,
            git_branch: Some(branch.to_owned()),
            changed_count: 0,
        };
        *self
            .projects
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = ListProjectsRes {
            projects: vec![project],
            active_project_id: Some("nacho".to_owned()),
        };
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

    fn seed_runtimes(&self, list: ListRuntimesRes) {
        *self
            .runtimes
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(list);
    }

    fn seed_assignment(&self, session_id: &str, runtime_id: &str) {
        self.assignments
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(session_id.to_owned(), runtime_id.to_owned());
    }

    fn seed_shell_view(&self, id: &str, title: &str, icon: &str, subtitle: Option<&str>) {
        self.shell_views
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(json!({
                "id": id,
                "title": title,
                "icon": icon,
                "subtitle": subtitle,
            }));
    }

    fn seed_accounts(&self, value: Value) {
        *self
            .accounts
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(value);
    }

    fn emitted(&self) -> Vec<String> {
        self.emitted
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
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

#[test]
fn mount_registers_left_rail_provider() {
    let host = FakeHost::default();
    block_on(api::mount(&host)).expect("mount");
    assert_eq!(
        host.calls
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone(),
        vec![
            "service.ui.shell.register_slot_provider".to_owned(),
            "service.storage.kv_get".to_owned(),
            "service.ui.register_keybindings".to_owned(),
        ]
    );
}

#[test]
fn render_draws_compact_action_bar_and_flat_thread_list() {
    let host = FakeHost::default();
    host.seed_project("main");
    host.seed_session("sess-1", "Refactor kernel", None);
    host.seed_session("sess-2", "Forked thread", Some("sess-1"));
    host.seed_project_assignment("sess-1", "nacho");
    let value = block_on(api::dispatch(&host, SERVICE, "render_ui", Value::Null)).expect("render");
    assert_eq!(value["root"]["style"]["width"], json!(252));
    let tree = value.to_string();
    for needle in [
        "Refactor kernel",
        "git-branch",
        "Settings",
        "sliders-horizontal",
        "sidebar_inline_search",
        "\"change_action\":\"set_search\"",
        "\"tooltip\":\"Workspaces\"",
        "\"tooltip\":\"New thread (Ctrl+N)\"",
        "rail-customize",
        "\"title\":\"Customize\"",
        "This machine",
        "nav-settings",
        "slide_right",
    ] {
        assert!(tree.contains(needle), "missing {needle}");
    }
    for absent in [
        "Without a workspace",
        "rail-folder-",
        "Plugins",
        "Agents & compute",
        "Execution runtime",
        "Day mode",
        "Night mode",
        "Preferences",
        "nav-plugins",
        "nav-agents",
        "nav-runtime",
        "nav-account",
        "rail-theme",
    ] {
        assert!(!tree.contains(absent), "unexpected {absent}");
    }
}

#[test]
fn thread_list_is_flat_without_project_headers_and_shows_project_on_cards() {
    let host = FakeHost::default();
    host.seed_project("feature/app-store");
    let empty_tree = render(&host);
    for needle in ["rail-project-switch", "No threads yet"] {
        assert!(empty_tree.contains(needle), "missing {needle}");
    }
    for absent in [
        "feature/app-store",
        "Without a workspace",
        "rail-folder-",
        "No workspace yet",
    ] {
        assert!(!empty_tree.contains(absent), "unexpected {absent}");
    }

    host.seed_session("sess-1", "Build feature", None);
    host.seed_session("sess-2", "Scratch note", None);
    host.seed_project_assignment("sess-1", "nacho");
    let tree = render(&host);
    for needle in [
        "\"folder\"",
        "nacho · This machine",
        "Build feature",
        "Scratch note",
    ] {
        assert!(tree.contains(needle), "missing {needle}");
    }
    for absent in ["\"NO\"", "Without a workspace", "rail-folder-"] {
        assert!(!tree.contains(absent), "unexpected {absent}");
    }
}

#[test]
fn compact_top_bar_has_inline_search_projects_and_new_thread_in_one_row() {
    let host = FakeHost::default();
    let surface = block_on(crate::render::surface(&host)).expect("surface");
    let nacho_contracts::ui::UiNode::Box { children, .. } = surface.root else {
        panic!("expected root box");
    };
    let nacho_contracts::ui::UiNode::Box {
        style,
        children: row_items,
    } = &children[1]
    else {
        panic!("expected action bar box");
    };
    assert_eq!(style.axis, nacho_contracts::ui::Axis::Horizontal);
    assert_eq!(row_items.len(), 4);
    assert_eq!(json!(row_items[1])["id"], "rail-search");
    assert_eq!(
        serde_json::to_value(&row_items[0]).expect("search json")["children"][0]["field_id"],
        json!("sidebar_inline_search")
    );
    let search_style = &json!(row_items[0])["style"];
    assert_eq!(search_style["flex_grow"], 1);
    assert_eq!(search_style["change_action"], "set_search");
    let projects = serde_json::to_value(&row_items[2]).expect("projects json");
    assert_eq!(
        (
            projects["id"].clone(),
            projects["icon"].clone(),
            projects["tooltip"].clone(),
            projects["service"].clone(),
            projects["action_id"].clone(),
            projects["payload"].clone(),
        ),
        (
            json!("rail-project-switch"),
            json!("folder"),
            json!("Workspaces"),
            json!("service.ui.shell"),
            json!("set_view"),
            json!({ "view": "settings", "tab": "workspaces" }),
        )
    );
    let new_thread = serde_json::to_value(&row_items[3]).expect("new thread json");
    assert_eq!(
        (
            new_thread["id"].clone(),
            new_thread["icon"].clone(),
            new_thread["tooltip"].clone(),
            new_thread["action_id"].clone(),
        ),
        (
            json!("rail-new-thread"),
            json!("square-pen"),
            json!("New thread (Ctrl+N)"),
            json!("new_thread"),
        )
    );
}

#[test]
fn threads_show_runtime_icons_and_labels() {
    let host = FakeHost::default();
    host.seed_runtimes(runtime_list(RuntimeReadiness::Ready, "local"));
    host.seed_session("sess-1", "Local thread", None);
    host.seed_session("sess-2", "Forked cloud thread", Some("sess-1"));
    host.seed_session("sess-3", "Cloud thread", None);
    host.seed_assignment("sess-2", "remote");
    host.seed_assignment("sess-3", "remote");
    let tree = render(&host);
    assert!(tree.contains("\"name\":\"laptop\""));
    assert!(tree.contains("\"name\":\"cloud\""));
    assert!(tree.contains("\"name\":\"git-branch\""));
    assert!(!tree.contains("+1"));
    assert!(tree.contains("Local thread"));
    assert!(tree.contains("Cloud thread"));
}

#[test]
fn footer_shows_runtime_setup_state_generically() {
    let host = FakeHost::default();
    host.seed_runtimes(runtime_list(RuntimeReadiness::NeedsAuth, "remote"));
    let tree = render(&host);
    assert!(tree.contains("Remote · Setup"));
    assert!(tree.contains("\"status_tone\":\"warning\""));

    host.seed_runtimes(runtime_list(RuntimeReadiness::NeedsAuth, "local"));
    let local_tree = render(&host);
    assert!(local_tree.contains("This machine"));
    assert!(!local_tree.contains("Remote · Setup"));
}

#[test]
fn search_filters_threads_and_clear_resets_inline_input() {
    let host = FakeHost::default();
    host.seed_project("main");
    host.seed_session("sess-1", "Alpha", None);
    host.seed_session("sess-2", "Beta", None);
    host.seed_project_assignment("sess-1", "nacho");

    action(&host, "set_search", json!({ "text": "bet" }));
    let filtered = render(&host);
    assert!(filtered.contains("Beta"));
    assert!(!filtered.contains("Alpha"));
    assert!(filtered.contains("rail-search-clear"));
    assert_eq!(host.studio()["search_query"], "bet");

    action(&host, "set_search", json!({ "text": "nacho" }));
    let by_project = render(&host);
    assert!(by_project.contains("Alpha"));
    assert!(!by_project.contains("Beta"));

    assert!(action(&host, "clear_search", Value::Null).ok);
    let cleared = render(&host);
    assert!(cleared.contains("Alpha"));
    assert!(cleared.contains("Beta"));
    assert!(!cleared.contains("rail-search-clear"));
    assert!(cleared.contains("sidebar_inline_search_1"));
    assert_eq!(host.studio()["search_query"], "");
}

#[test]
fn new_thread_clears_selection_and_remembers_last_workspace() {
    let host = FakeHost::default();
    host.seed_project("main");
    host.seed_runtimes(runtime_list(RuntimeReadiness::Ready, "local"));
    host.select("sess-1");
    let response = action(&host, "new_thread", Value::Null);
    assert!(response.ok);
    let studio = host.studio();
    assert!(studio["selected_session_id"].is_null());
    assert_eq!(studio["active_view"], "chat");
    assert_eq!(
        host.projects
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .active_project_id
            .as_deref(),
        Some("nacho")
    );
    let sessions = host
        .sessions
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    assert!(sessions.is_empty());
    assert_eq!(host.emitted().last(), Some(&topics::UI_UPDATED.to_owned()));

    let with_project = action(&host, "new_thread", json!({ "project_id": "nacho" }));
    assert!(with_project.ok);
    assert_eq!(
        host.projects
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .active_project_id
            .as_deref(),
        Some("nacho")
    );
}

#[test]
fn new_thread_without_previous_workspace_stays_on_no_workspace() {
    let host = FakeHost::default();
    let response = action(&host, "new_thread", Value::Null);
    assert!(response.ok);
    assert_eq!(
        host.projects
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .active_project_id,
        None
    );
}

#[test]
fn delete_session_removes_thread_and_clears_selection() {
    let host = FakeHost::default();
    host.seed_project("main");
    host.seed_session("sess-1", "First", None);
    host.seed_session("sess-2", "Second", None);
    host.select("sess-1");
    let res = action(&host, "delete_session", json!({ "session_id": "sess-1" }));
    assert!(res.ok);
    assert!(host.studio()["selected_session_id"].is_null());
    assert_eq!(
        host.projects
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .active_project_id
            .as_deref(),
        Some("nacho")
    );
    let tree = render(&host);
    assert!(!tree.contains("First"));
    assert!(tree.contains("Second"));
    assert!(tree.contains("thread-archive-sess-2"));
}

#[test]
fn archive_and_restore_thread_updates_archived_dock() {
    let host = FakeHost::default();
    host.seed_project("main");
    host.seed_session("sess-1", "First", None);
    host.seed_session("sess-2", "Second", None);
    host.select("sess-1");
    let res = action(&host, "archive_session", json!({ "session_id": "sess-1" }));
    assert!(res.ok);
    assert!(host.studio()["selected_session_id"].is_null());
    assert_eq!(
        host.projects
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .active_project_id
            .as_deref(),
        Some("nacho")
    );
    let collapsed = render(&host);
    assert!(!collapsed.contains("First"));
    assert!(collapsed.contains("Second"));
    assert!(collapsed.contains("sidebar-archived-toggle"));
    assert!(collapsed.contains("Archived"));

    let expanded_res = action(&host, "toggle_archived", json!({}));
    assert!(expanded_res.ok);
    let expanded = render(&host);
    assert!(expanded.contains("First"));
    assert!(expanded.contains("thread-restore-sess-1"));

    let restored = action(
        &host,
        "unarchive_session",
        json!({ "session_id": "sess-1" }),
    );
    assert!(restored.ok);
    let final_tree = render(&host);
    assert!(final_tree.contains("First"));
    assert!(!final_tree.contains("sidebar-archived-toggle"));
}

#[test]
fn collapsed_sidebar_renders_compact_icon_rail() {
    let host = FakeHost::default();
    host.store
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .insert(
            ("ui_state".to_owned(), "studio".to_owned()),
            json!({ "sidebar_open": false, "active_view": "plugins" }),
        );
    let value = block_on(api::dispatch(&host, SERVICE, "render_ui", Value::Null)).expect("render");
    assert_eq!(value["root"]["style"]["width"], json!(48));
    let tree = value.to_string();
    assert!(tree.contains("toggle_sidebar"));
    assert!(tree.contains("panel-left"));
    assert!(tree.contains("new_thread"));
    assert!(tree.contains("rail-project-switch"));
    assert!(tree.contains("rail-search"));
    assert!(tree.contains("rail-customize"));
    for icon in [
        "compact-cpu",
        "compact-puzzle",
        "compact-sliders-horizontal",
        "sidebar-theme",
    ] {
        assert!(!tree.contains(icon));
    }
    assert!(!tree.contains("nav-plugins"));
    assert!(tree.contains("nav-settings"));
}

#[test]
fn render_returns_ui_surface() {
    let host = FakeHost::default();
    let value = block_on(api::dispatch(&host, SERVICE, "render_ui", Value::Null)).expect("render");
    let surface: UiSurface = serde_json::from_value(value).expect("surface");
    assert_eq!(surface.id, "nacho.ui.sidebar.left-rail");
    assert_eq!(surface.priority, 100);
}

#[test]
fn account_sign_out_is_last_and_styled_danger() {
    let host = FakeHost::default();
    *host
        .accounts
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = Some(json!({
        "accounts": [{
            "id": "remote",
            "plugin_id": "nacho.runtime.remote",
            "service": "service.runtime.remote",
            "label": "Remote",
            "icon": "cloud",
            "status": "signed_in",
            "identity": "Workspace member",
            "detail": null,
            "sign_in_action": "sign_in",
            "sign_out_action": "sign_out"
        }],
        "primary_id": "remote"
    }));
    let tree = render(&host);
    let settings_idx = tree.find("nav-settings").expect("settings item");
    let signout_idx = tree.find("account-signout-remote").expect("signout item");
    assert!(settings_idx < signout_idx);
    assert!(!tree.contains("rail-theme"));
    assert!(tree.contains("\"tone\":\"danger\""));
    assert!(tree.contains("\"divider\":\"before\""));
}

#[test]
fn subagents_are_hidden_from_sidebar_and_only_counted_when_running() {
    let host = FakeHost::default();
    host.seed_session("root-1", "Main orchestration thread", None);
    host.seed_subagent("sub-1", "@review · Smoke test", "root-1");
    host.seed_subagent("sub-2", "@build · Smoke test", "root-1");
    let idle_tree = render(&host);
    assert!(idle_tree.contains("Main orchestration thread"));
    assert!(!idle_tree.contains("+2"));
    assert!(!idle_tree.contains("+1"));
    assert!(!idle_tree.contains("@review"));
    assert!(!idle_tree.contains("@build"));

    host.mark_running("sub-1");
    let one_running = render(&host);
    assert!(one_running.contains("+1"));
    assert!(!one_running.contains("+2"));

    host.mark_running("sub-2");
    let two_running = render(&host);
    assert!(two_running.contains("+2"));
}

fn target(id: &str, label: &str, icon: &str, readiness: RuntimeReadiness) -> RuntimeTarget {
    RuntimeTarget {
        id: id.to_owned(),
        plugin_id: format!("nacho.runtime.{id}"),
        service: format!("service.runtime.{id}"),
        label: label.to_owned(),
        icon: icon.to_owned(),
        description: String::new(),
        connection_id: None,
        priority: 0,
        enabled: true,
        readiness,
        status_detail: None,
        connect_action: None,
        connect_label: None,
        disconnect_action: None,
        deploy_plan: None,
        inventory: None,
        capabilities: Vec::new(),
    }
}

fn runtime_list(remote_readiness: RuntimeReadiness, default_runtime_id: &str) -> ListRuntimesRes {
    ListRuntimesRes {
        runtimes: vec![
            target("local", "This machine", "laptop", RuntimeReadiness::Ready),
            target("remote", "Remote", "cloud", remote_readiness),
        ],
        default_runtime_id: default_runtime_id.to_owned(),
    }
}

#[test]
fn modal_rename_and_search_keep_the_selected_session() {
    let host = FakeHost::default();
    host.seed_session("s", "Old title", None);
    assert!(action(&host, "rename_thread", json!({"session_id":"s"})).ok);
    assert!(render(&host).contains("title-s"));
    assert!(
        action(
            &host,
            "save_title",
            json!({"fields":{"title-s":"New title"}})
        )
        .ok
    );
    assert!(action(&host, "open_search", Value::Null).ok);
    assert!(render(&host).contains("thread-dialog"));
    assert!(action(&host, "search_submit", json!({"value":"new title"})).ok);
    assert_eq!(host.studio()["selected_session_id"], "s");
    assert!(!render(&host).contains("thread-dialog"));
    assert!(render(&host).contains("New title"));
}

fn scroll_child_ids(surface: &UiSurface, scroll_id: &str) -> Vec<String> {
    fn visit(node: &nacho_contracts::ui::UiNode, scroll_id: &str) -> Option<Vec<String>> {
        match node {
            nacho_contracts::ui::UiNode::Scroll { id, children, .. } if id == scroll_id => Some(
                children
                    .iter()
                    .filter_map(|child| match child {
                        nacho_contracts::ui::UiNode::Box { style, children } => {
                            assert!(style.key.is_some());
                            assert_eq!(style.layout_transition.as_ref()?.duration_ms, 210);
                            match children.first()? {
                                nacho_contracts::ui::UiNode::Clickable { id, .. } => {
                                    Some(id.clone())
                                }
                                _ => None,
                            }
                        }
                        _ => None,
                    })
                    .collect(),
            ),
            nacho_contracts::ui::UiNode::Box { children, .. }
            | nacho_contracts::ui::UiNode::Scroll { children, .. }
            | nacho_contracts::ui::UiNode::Clickable { children, .. }
            | nacho_contracts::ui::UiNode::Row { children, .. }
            | nacho_contracts::ui::UiNode::Column { children, .. } => {
                children.iter().find_map(|child| visit(child, scroll_id))
            }
            _ => None,
        }
    }
    visit(&surface.root, scroll_id).unwrap_or_default()
}

fn find_clickable<'a>(
    node: &'a nacho_contracts::ui::UiNode,
    target_id: &str,
) -> Option<&'a nacho_contracts::ui::UiNode> {
    match node {
        nacho_contracts::ui::UiNode::Clickable { id, .. } if id == target_id => Some(node),
        nacho_contracts::ui::UiNode::Box { children, .. }
        | nacho_contracts::ui::UiNode::Scroll { children, .. }
        | nacho_contracts::ui::UiNode::Clickable { children, .. }
        | nacho_contracts::ui::UiNode::Row { children, .. }
        | nacho_contracts::ui::UiNode::Column { children, .. } => children
            .iter()
            .find_map(|child| find_clickable(child, target_id)),
        _ => None,
    }
}

#[test]
fn thread_list_sorts_newest_first_across_workspaces_and_running_states() {
    let host = FakeHost::default();
    *host
        .projects
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = ListProjectsRes {
        projects: vec![
            ProjectInfo {
                id: "proj-a".to_owned(),
                name: "alpha".to_owned(),
                root_path: "/workspace/alpha".to_owned(),
                remote_url: None,
                git_branch: Some("main".to_owned()),
                changed_count: 0,
            },
            ProjectInfo {
                id: "proj-b".to_owned(),
                name: "beta".to_owned(),
                root_path: "/workspace/beta".to_owned(),
                remote_url: None,
                git_branch: Some("main".to_owned()),
                changed_count: 0,
            },
        ],
        active_project_id: Some("proj-a".to_owned()),
    };
    host.seed_session_at("thread-9a", "Oldest idle", 100, 100);
    host.seed_session_at("thread-1b", "Newest no-workspace", 500, 500);
    host.seed_session_at("thread-7c", "Middle running", 300, 300);
    host.seed_session_at("thread-2d", "Updated old thread", 50, 400);
    host.seed_session_at("thread-0e", "Tie older id", 200, 200);
    host.seed_session_at("thread-ff", "Tie newer id", 200, 200);
    host.seed_project_assignment("thread-9a", "proj-a");
    host.seed_project_assignment("thread-7c", "proj-b");
    host.seed_project_assignment("thread-2d", "proj-a");
    host.mark_running("thread-7c");

    let surface = block_on(crate::render::surface(&host)).expect("surface");
    let order = scroll_child_ids(&surface, "sidebar-threads");
    assert_eq!(
        order,
        vec![
            "thread-thread-1b",
            "thread-thread-2d",
            "thread-thread-7c",
            "thread-thread-ff",
            "thread-thread-0e",
            "thread-thread-9a",
        ]
    );
}

#[test]
fn archived_list_sorts_newest_first_with_id_descending_tie_break() {
    let host = FakeHost::default();
    host.seed_archived_session_at("arch-a", "Old archived", 100, 100);
    host.seed_archived_session_at("arch-c", "Newest archived", 300, 300);
    host.seed_archived_session_at("arch-b", "Tie low", 200, 200);
    host.seed_archived_session_at("arch-z", "Tie high", 200, 200);
    assert!(action(&host, "toggle_archived", json!({})).ok);

    let surface = block_on(crate::render::surface(&host)).expect("surface");
    let order = scroll_child_ids(&surface, "sidebar-archived-list");
    assert_eq!(
        order,
        vec![
            "thread-arch-c",
            "thread-arch-z",
            "thread-arch-b",
            "thread-arch-a",
        ]
    );
}

#[test]
fn thread_row_subtitle_truncates_on_single_line_next_to_working_badge() {
    let host = FakeHost::default();
    host.seed_project("main");
    host.seed_runtimes(ListRuntimesRes {
        runtimes: vec![target("cloud", "Cloud", "cloud", RuntimeReadiness::Ready)],
        default_runtime_id: "cloud".to_owned(),
    });
    host.seed_session_at("sess-work", "yooo waddup", 100, 100);
    host.seed_project_assignment("sess-work", "nacho");
    host.seed_assignment("sess-work", "cloud");
    host.mark_running("sess-work");

    let surface = block_on(crate::render::surface(&host)).expect("surface");
    let card = find_clickable(&surface.root, "thread-sess-work").expect("thread card");
    let card_json = serde_json::to_value(card).expect("card json");
    let top = &card_json["children"][0];
    let wrapper = &top["children"][0]["children"][0];
    assert_eq!(wrapper["style"]["key"], "sidebar-title-sess-work");
    let title = &wrapper["children"][0];
    assert_eq!(title["truncate"], json!(true));
    let bottom = &card_json["children"][1];
    assert_eq!(bottom["style"]["overflow"], json!("hidden"));
    let left = &bottom["children"][0];
    assert_eq!(left["style"]["flex_grow"], json!(1));
    assert_eq!(left["style"]["overflow"], json!("hidden"));
    let subtitle = &left["children"][1];
    assert_eq!(subtitle["value"], json!("nacho · Cloud"));
    assert_eq!(subtitle["truncate"], json!(true));
    let right = &bottom["children"][1];
    assert_eq!(right["type"], json!("box"));
    assert_eq!(right["style"]["axis"], json!("horizontal"));
    assert_eq!(right["children"][0]["type"], json!("spinner"));
    assert_eq!(right["children"][0]["label"], json!("Working"));
}

struct SummaryAwareHost {
    inner: FakeHost,
    summary: Option<u64>,
    calls: Mutex<Vec<String>>,
}

impl Host for SummaryAwareHost {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        self.calls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(format!("{service}.{method}"));
        if service == services::PLUGIN_REPOS && method == "summary" {
            return Box::pin(async move {
                match self.summary {
                    Some(count) => Ok(json!({ "updates_available": count })),
                    None => Err(HostError::new("unknown_method", "unsupported")),
                }
            });
        }
        self.inner.call(service, method, input)
    }

    fn emit<'a>(&'a self, topic: &'a str, data: Value) -> HostFuture<'a, Result<(), HostError>> {
        self.inner.emit(topic, data)
    }
}

#[test]
fn customize_badge_prefers_plugin_repos_summary_and_falls_back_on_unknown_method() {
    let fast = SummaryAwareHost {
        inner: FakeHost {
            updates: 9,
            ..FakeHost::default()
        },
        summary: Some(4),
        calls: Mutex::new(Vec::new()),
    };
    let surface = block_on(crate::render::surface(&fast)).expect("surface");
    let rendered = serde_json::to_value(&surface).expect("json").to_string();
    assert!(rendered.contains("\"badge\":\"4\""));
    let fast_calls = fast.calls.lock().unwrap();
    assert!(fast_calls.iter().any(|c| c == "service.plugin_repos.summary"));
    assert!(!fast_calls.iter().any(|c| c == "service.plugin_repos.get_state"));

    let fallback = SummaryAwareHost {
        inner: FakeHost {
            updates: 7,
            ..FakeHost::default()
        },
        summary: None,
        calls: Mutex::new(Vec::new()),
    };
    let surface = block_on(crate::render::surface(&fallback)).expect("surface");
    let rendered = serde_json::to_value(&surface).expect("json").to_string();
    assert!(rendered.contains("\"badge\":\"7\""));
    let fb_calls = fallback.calls.lock().unwrap();
    assert!(fb_calls.iter().any(|c| c == "service.plugin_repos.summary"));
    assert!(fb_calls.iter().any(|c| c == "service.plugin_repos.get_state"));
}

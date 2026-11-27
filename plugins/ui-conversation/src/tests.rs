use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Mutex;

use nacho_contracts::agent::{LoopPhase, RunTurnReq, TurnRes};
use nacho_contracts::runtime::{
    CloudOnboardingState, GetThreadRuntimeReq, ListRuntimesRes, RuntimeReadiness, RuntimeTarget,
    SetDefaultRuntimeReq, SetThreadRuntimeReq, ThreadRuntimeRes,
};
use nacho_contracts::services;
use nacho_contracts::session::{
    CreateSessionReq, ForkSessionReq, GetEventsReq, SessionEvent, SessionMeta,
};
use nacho_contracts::storage::{KvGetReq, KvPutReq};
use nacho_contracts::topics;
use nacho_contracts::ui::{UiActionRes, UiSlot, UiSurface};
use serde_json::{Value, json};

use crate::api;
use crate::host::{Host, HostError, HostFuture};
use crate::manifest::SERVICE;

#[derive(Default)]
struct FakeHost {
    store: Mutex<BTreeMap<(String, String), Value>>,
    sessions: Mutex<Vec<SessionMeta>>,
    events: Mutex<BTreeMap<String, Vec<SessionEvent>>>,
    files: Mutex<BTreeMap<String, String>>,
    turns: Mutex<Vec<RunTurnReq>>,
    runtime_turns: Mutex<Vec<RunTurnReq>>,
    runtimes: Mutex<Option<ListRuntimesRes>>,
    assignments: Mutex<BTreeMap<String, String>>,
    runtime_error: Mutex<Option<HostError>>,
    thread_runtime_sets: Mutex<Vec<(String, String)>>,
    default_runtime_sets: Mutex<Vec<String>>,
    calls: Mutex<Vec<String>>,
    emitted: Mutex<Vec<String>>,
}

impl FakeHost {
    fn handle(&self, service: &str, method: &str, input: Value) -> Result<Value, HostError> {
        match (service, method) {
            (services::STORAGE, "kv_get") => self.kv_get(input),
            (services::STORAGE, "kv_put") => self.kv_put(input),
            (services::SESSION, "list_sessions") => self.list_sessions(),
            (services::SESSION, "create_session") => self.create_session(input),
            (services::SESSION, "fork_session") => self.fork_session(input),
            (services::SESSION, "get_events") => self.get_events(input),
            (services::WORKSPACE, "snapshot") => self.snapshot(),
            (services::RUNTIMES, "list") => self.runtime_list(),
            (services::RUNTIMES, "get_thread_runtime") => self.get_thread_runtime(input),
            (services::RUNTIMES, "set_thread_runtime") => self.set_thread_runtime(input),
            (services::RUNTIMES, "set_default") => self.set_default(input),
            (services::RUNTIMES, "run_turn") => self.runtime_run_turn(input),
            (services::LOOP, "run_turn") => self.run_turn(input),
            (services::UI, "register_provider") => Ok(Value::Null),
            _ => Err(HostError::new("unknown", "unknown call")),
        }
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
        let meta = SessionMeta {
            id: request.id,
            title: request.title,
            parent_session_id: None,
            forked_from_seq: None,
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
            parent_session_id: Some(request.source_session_id),
            forked_from_seq: None,
        };
        self.sessions
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(meta.clone());
        Ok(json!(meta))
    }

    fn get_events(&self, input: Value) -> Result<Value, HostError> {
        let request: GetEventsReq = decode(input)?;
        let events = self
            .events
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&request.session_id)
            .cloned()
            .unwrap_or_default();
        Ok(json!({ "events": events }))
    }

    fn snapshot(&self) -> Result<Value, HostError> {
        let files = self
            .files
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        Ok(json!({ "files": files }))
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
        self.turns
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(request);
        Ok(json!(turn))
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

    fn get_thread_runtime(&self, input: Value) -> Result<Value, HostError> {
        let request: GetThreadRuntimeReq = decode(input)?;
        let runtimes = self
            .runtimes
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
            .ok_or_else(|| HostError::new("unknown", "unknown call"))?;
        let assigned = self
            .assignments
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&request.session_id)
            .cloned();
        let response = ThreadRuntimeRes {
            session_id: request.session_id,
            runtime_id: assigned.unwrap_or(runtimes.default_runtime_id),
        };
        Ok(json!(response))
    }

    fn set_thread_runtime(&self, input: Value) -> Result<Value, HostError> {
        let request: SetThreadRuntimeReq = decode(input)?;
        self.thread_runtime_sets
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push((request.session_id, request.runtime_id));
        Ok(Value::Null)
    }

    fn set_default(&self, input: Value) -> Result<Value, HostError> {
        let request: SetDefaultRuntimeReq = decode(input)?;
        self.default_runtime_sets
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(request.runtime_id);
        Ok(Value::Null)
    }

    fn runtime_run_turn(&self, input: Value) -> Result<Value, HostError> {
        if let Some(error) = self
            .runtime_error
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
        {
            return Err(error);
        }
        let configured = self
            .runtimes
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .is_some();
        if !configured {
            return Err(HostError::new("unknown", "unknown call"));
        }
        let request: RunTurnReq = decode(input)?;
        let turn = TurnRes {
            session_id: request.session_id.clone(),
            turn_id: 1,
            step: 1,
            phase: LoopPhase::Completed {
                answer: "cloud".to_owned(),
            },
            steps_executed: 1,
        };
        self.runtime_turns
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(request);
        Ok(json!(turn))
    }

    fn seed_runtimes(&self, list: ListRuntimesRes) {
        *self
            .runtimes
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(list);
    }

    fn seed_runtime_error(&self, code: &str, message: &str) {
        *self
            .runtime_error
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(HostError::new(code, message));
    }

    fn studio(&self) -> Value {
        self.store
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&("ui_state".to_owned(), "studio".to_owned()))
            .cloned()
            .unwrap_or(Value::Null)
    }

    fn seed_studio(&self, value: Value) {
        self.store
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(("ui_state".to_owned(), "studio".to_owned()), value);
    }

    fn emitted(&self) -> Vec<String> {
        self.emitted
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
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

    fn emit<'a>(&'a self, topic: &'a str, _data: Value) -> HostFuture<'a, Result<(), HostError>> {
        self.emitted
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(topic.to_owned());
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
    let value = block_on(api::dispatch(host, SERVICE, "render_ui", Value::Null)).unwrap();
    value.to_string()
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

#[test]
fn mount_registers_center_stage_provider() {
    let host = FakeHost::default();
    block_on(api::mount(&host)).expect("mount");
    let calls = host
        .calls
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    assert_eq!(calls, vec!["service.ui.register_provider".to_owned()]);
}

#[test]
fn empty_thread_renders_composer_hero() {
    let host = FakeHost::default();
    let tree = render(&host);
    assert!(tree.contains("Describe what you want to build"));
    assert!(tree.contains("Create hello.txt"));
    assert!(tree.contains("conv-runtime-pill"));
    assert!(tree.contains("This machine"));
    assert!(!tree.contains("Sign in with Cloudflare"));
    assert!(tree.contains("Code Mode"));
}

#[test]
fn onboarding_card_renders_for_unconfigured_cloud() {
    let host = FakeHost::default();
    host.seed_runtimes(runtime_list(CloudOnboardingState::Unconfigured, "local"));
    let tree = render(&host);
    assert!(tree.contains("Run threads on Cloudflare"));
    assert!(tree.contains("Cloud threads stay durable across devices with zero URL setup."));
    assert!(tree.contains("Sign in with Cloudflare"));
    assert!(tree.contains("Skip — use this machine"));
    assert!(tree.contains("cf-sign-in"));
    assert!(tree.contains("cf-skip"));
}

#[test]
fn onboarding_card_renders_error_retry() {
    let host = FakeHost::default();
    host.seed_runtimes(runtime_list(
        CloudOnboardingState::Error {
            message: "worker deploy failed".to_owned(),
        },
        "local",
    ));
    let tree = render(&host);
    assert!(tree.contains("Cloudflare setup needs attention"));
    assert!(tree.contains("worker deploy failed"));
    assert!(tree.contains("Try again"));
}

#[test]
fn onboarding_card_hidden_when_skipped_or_connected() {
    let skipped = FakeHost::default();
    skipped.seed_runtimes(runtime_list(CloudOnboardingState::Skipped, "local"));
    let tree = render(&skipped);
    assert!(!tree.contains("Run threads on Cloudflare"));
    assert!(!tree.contains("Sign in with Cloudflare"));

    let connected = FakeHost::default();
    connected.seed_runtimes(runtime_list(
        CloudOnboardingState::Connected {
            account: "nacho@example.com".to_owned(),
        },
        "cloudflare",
    ));
    let tree = render(&connected);
    assert!(!tree.contains("Run threads on Cloudflare"));
}

#[test]
fn composer_pill_reflects_active_runtime() {
    let host = FakeHost::default();
    host.seed_runtimes(runtime_list(CloudOnboardingState::Skipped, "cloudflare"));
    let tree = render(&host);
    assert!(tree.contains("\"id\":\"conv-runtime-pill\""));
    assert!(tree.contains("Cloudflare"));
    assert!(tree.contains("\"icon\":\"cloud\""));
}

#[test]
fn cycle_runtime_advances_default_target() {
    let host = FakeHost::default();
    host.seed_runtimes(runtime_list(CloudOnboardingState::Skipped, "local"));
    let response = action(&host, "cycle_runtime", Value::Null);
    assert!(response.ok);
    let sets = host
        .default_runtime_sets
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    assert_eq!(sets, vec!["cloudflare".to_owned()]);
    assert_eq!(host.emitted(), vec![topics::UI_UPDATED.to_owned()]);
}

#[test]
fn cycle_runtime_updates_selected_thread() {
    let host = FakeHost::default();
    host.seed_runtimes(runtime_list(CloudOnboardingState::Skipped, "local"));
    host.seed_studio(json!({ "selected_session_id": "sess-1" }));
    let response = action(&host, "cycle_runtime", Value::Null);
    assert!(response.ok);
    let sets = host
        .thread_runtime_sets
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    assert_eq!(sets, vec![("sess-1".to_owned(), "cloudflare".to_owned())]);
}

#[test]
fn send_prompt_routes_to_runtime_registry() {
    let host = FakeHost::default();
    host.seed_runtimes(runtime_list(CloudOnboardingState::Skipped, "local"));
    let response = action(
        &host,
        "send_prompt",
        json!({ "fields": { "prompt": "run in the cloud" } }),
    );
    assert!(response.ok);
    let calls = host
        .calls
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    assert!(calls.contains(&"service.runtimes.run_turn".to_owned()));
    assert!(!calls.contains(&"service.loop.run_turn".to_owned()));
    let runtime_turns = host
        .runtime_turns
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    assert_eq!(runtime_turns.len(), 1);
}

#[test]
fn runtime_errors_propagate_without_loop_fallback() {
    let host = FakeHost::default();
    host.seed_runtimes(runtime_list(CloudOnboardingState::Unconfigured, "local"));
    host.seed_runtime_error("cloudflare_unconfigured", "no worker configured");
    let response = action(
        &host,
        "send_prompt",
        json!({ "fields": { "prompt": "run in the cloud" } }),
    );
    assert!(!response.ok);
    let message = response.message.unwrap_or_default();
    assert!(message.contains("cloudflare_unconfigured"));
    let calls = host
        .calls
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    assert!(!calls.contains(&"service.loop.run_turn".to_owned()));
}

#[test]
fn header_shows_thread_runtime_indicator() {
    let host = FakeHost::default();
    host.seed_runtimes(runtime_list(CloudOnboardingState::Skipped, "cloudflare"));
    host.seed_studio(json!({ "selected_session_id": "sess-1" }));
    let events = vec![event(1, "user_message", json!({ "content": "hi" }))];
    host.events
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .insert("sess-1".to_owned(), events);
    let tree = render(&host);
    assert!(tree.contains("\"name\":\"cloud\""));
    assert!(tree.contains("Cloudflare"));
}

#[test]
fn send_prompt_creates_session_and_runs_turn() {
    let host = FakeHost::default();
    let response = action(
        &host,
        "send_prompt",
        json!({ "fields": { "prompt": "Build a tiny app" } }),
    );
    assert!(response.ok);
    let turns = host
        .turns
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].prompt, "Build a tiny app");
    assert_eq!(turns[0].model_config.provider, "mock");
    assert!(host.studio()["selected_session_id"].as_str().is_some());
    assert_eq!(host.emitted(), vec![topics::UI_UPDATED.to_owned()]);
}

#[test]
fn conversation_renders_messages_and_tool_calls() {
    let host = FakeHost::default();
    host.seed_studio(json!({
        "selected_session_id": "sess-1",
        "sidebar_open": true,
        "drawer": "closed",
    }));
    let events = vec![
        event(1, "user_message", json!({ "content": "hello there" })),
        event(
            2,
            "tool_call",
            json!({ "call_id": "call-7", "code": "print(1)", "language": "nacho-script" }),
        ),
        event(
            3,
            "tool_result",
            json!({ "call_id": "call-7", "result": { "stdout": "1", "stderr": "", "exit_code": 0, "backend_used": "wasm" } }),
        ),
        event(4, "assistant_message", json!({ "content": "## Answer" })),
    ];
    host.events
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .insert("sess-1".to_owned(), events);
    host.files
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .insert("hello.txt".to_owned(), "hi".to_owned());
    let tree = render(&host);
    assert!(tree.contains("hello there"));
    assert!(tree.contains("code_exec"));
    assert!(tree.contains("exit 0"));
    assert!(tree.contains("CHANGED FILES"));
    assert!(tree.contains("Resume"));
}

#[test]
fn quick_prompt_and_open_file_update_state() {
    let host = FakeHost::default();
    let response = action(
        &host,
        "send_quick_prompt",
        json!({ "prompt": "Write note.md" }),
    );
    assert!(response.ok);
    let response = action(&host, "open_file", json!({ "path": "note.md" }));
    assert!(response.ok);
    let studio = host.studio();
    assert_eq!(studio["selected_file"], "note.md");
    assert_eq!(studio["drawer"], "files");
}

#[test]
fn fork_session_switches_selection() {
    let host = FakeHost::default();
    host.seed_studio(json!({ "selected_session_id": "sess-1" }));
    let response = action(&host, "fork_session", Value::Null);
    assert!(response.ok);
    assert_ne!(host.studio()["selected_session_id"], "sess-1");
}

fn event(seq: u64, kind: &str, payload: Value) -> SessionEvent {
    SessionEvent {
        seq,
        session_id: "sess-1".to_owned(),
        kind: kind.to_owned(),
        payload,
    }
}

fn target(id: &str, label: &str, icon: &str) -> RuntimeTarget {
    RuntimeTarget {
        id: id.to_owned(),
        plugin_id: format!("nacho.runtime.{id}"),
        service: format!("service.runtime.{id}"),
        label: label.to_owned(),
        icon: icon.to_owned(),
        description: String::new(),
        priority: 0,
        readiness: RuntimeReadiness::Ready,
        status_detail: None,
    }
}

fn runtime_list(onboarding: CloudOnboardingState, default_runtime_id: &str) -> ListRuntimesRes {
    ListRuntimesRes {
        runtimes: vec![
            target("local", "This machine", "laptop"),
            target("cloudflare", "Cloudflare", "cloud"),
        ],
        default_runtime_id: default_runtime_id.to_owned(),
        onboarding,
    }
}

#[test]
fn render_returns_ui_surface() {
    let host = FakeHost::default();
    let value = block_on(api::dispatch(&host, SERVICE, "render_ui", Value::Null)).expect("render");
    let surface: UiSurface = serde_json::from_value(value).expect("surface");
    assert_eq!(
        surface.slot,
        UiSlot::Named {
            name: "center_stage".to_owned()
        }
    );
    assert_eq!(surface.priority, 100);
}

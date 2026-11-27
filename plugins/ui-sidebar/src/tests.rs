use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Mutex;

use nacho_contracts::runtime::{
    CloudOnboardingState, ListRuntimesRes, RuntimeReadiness, RuntimeTarget,
};
use nacho_contracts::services;
use nacho_contracts::session::{CreateSessionReq, SessionMeta};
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
    runtimes: Mutex<Option<ListRuntimesRes>>,
    assignments: Mutex<BTreeMap<String, String>>,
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
            (services::RUNTIMES, "list") => self.runtime_list(),
            (services::RUNTIMES, "list_thread_runtimes") => self.list_thread_runtimes(),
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

    fn studio(&self) -> Value {
        self.store
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&("ui_state".to_owned(), "studio".to_owned()))
            .cloned()
            .unwrap_or(Value::Null)
    }

    fn seed_session(&self, id: &str, title: &str, parent: Option<&str>) {
        self.sessions
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(SessionMeta {
                id: id.to_owned(),
                title: title.to_owned(),
                parent_session_id: parent.map(str::to_owned),
                forked_from_seq: None,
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
    let calls = host
        .calls
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    assert_eq!(calls, vec!["service.ui.register_provider".to_owned()]);
}

#[test]
fn render_draws_rail_threads_and_footer() {
    let host = FakeHost::default();
    host.seed_session("sess-1", "Refactor kernel", None);
    host.seed_session("sess-2", "Forked thread", Some("sess-1"));
    let value = block_on(api::dispatch(&host, SERVICE, "render_ui", Value::Null)).expect("render");
    assert_eq!(value["root"]["style"]["width"], json!(256));
    let tree = value.to_string();
    assert!(tree.contains("Refactor kernel"));
    assert!(tree.contains("git-branch"));
    assert!(tree.contains("HARNESS"));
    assert!(tree.contains("Ctrl+K"));
    assert!(tree.contains("sun"));
    assert!(tree.contains("This machine"));
    assert!(tree.contains("rail-connect-cloud"));
}

#[test]
fn threads_show_runtime_icons_and_labels() {
    let host = FakeHost::default();
    host.seed_runtimes(runtime_list(CloudOnboardingState::Skipped, "local"));
    host.seed_session("sess-1", "Local thread", None);
    host.seed_session("sess-2", "Forked cloud thread", Some("sess-1"));
    host.seed_session("sess-3", "Cloud thread", None);
    host.seed_assignment("sess-2", "cloudflare");
    host.seed_assignment("sess-3", "cloudflare");
    let tree = render(&host);
    assert!(tree.contains("\"icon\":\"laptop\""));
    assert!(tree.contains("\"icon\":\"cloud\""));
    assert!(tree.contains("\"icon\":\"git-branch\""));
    assert!(tree.contains("\"subtitle\":\"This machine\""));
    assert!(tree.contains("\"subtitle\":\"Cloudflare\""));
    assert!(!tree.contains("\"subtitle\":\"sess-1\""));
}

#[test]
fn footer_shows_cloudflare_setup_state() {
    let host = FakeHost::default();
    host.seed_runtimes(runtime_list(CloudOnboardingState::Unconfigured, "local"));
    let tree = render(&host);
    assert!(tree.contains("Cloudflare · Setup"));
    assert!(tree.contains("\"tone\":\"warning\""));
    assert!(!tree.contains("rail-connect-cloud"));
}

#[test]
fn footer_offers_connect_when_cloud_is_skipped() {
    let host = FakeHost::default();
    host.seed_runtimes(runtime_list(CloudOnboardingState::Skipped, "local"));
    let tree = render(&host);
    assert!(tree.contains("This machine"));
    assert!(tree.contains("\"tone\":\"success\""));
    assert!(tree.contains("rail-connect-cloud"));
    assert!(tree.contains("reset_onboarding"));
}

#[test]
fn footer_shows_connected_cloudflare() {
    let host = FakeHost::default();
    host.seed_runtimes(runtime_list(
        CloudOnboardingState::Connected {
            account: "nacho@example.com".to_owned(),
        },
        "cloudflare",
    ));
    let tree = render(&host);
    assert!(tree.contains("Cloudflare"));
    assert!(tree.contains("\"tone\":\"success\""));
    assert!(!tree.contains("rail-connect-cloud"));
}

#[test]
fn search_filters_threads() {
    let host = FakeHost::default();
    host.seed_session("sess-1", "Alpha", None);
    host.seed_session("sess-2", "Beta", None);
    action(&host, "set_search", json!({ "text": "bet" }));
    let tree = render(&host);
    assert!(tree.contains("Beta"));
    assert!(!tree.contains("Alpha"));
    assert_eq!(host.studio()["search_query"], "bet");
}

#[test]
fn new_session_creates_and_selects() {
    let host = FakeHost::default();
    let response = action(&host, "new_session", Value::Null);
    assert!(response.ok);
    let studio = host.studio();
    assert!(studio["selected_session_id"].as_str().is_some());
    assert_eq!(host.emitted(), vec![topics::UI_UPDATED.to_owned()]);
}

#[test]
fn select_session_persists_choice() {
    let host = FakeHost::default();
    let response = action(&host, "select_session", json!({ "session_id": "sess-9" }));
    assert!(response.ok);
    assert_eq!(host.studio()["selected_session_id"], "sess-9");
}

#[test]
fn render_returns_ui_surface() {
    let host = FakeHost::default();
    let value = block_on(api::dispatch(&host, SERVICE, "render_ui", Value::Null)).expect("render");
    let surface: UiSurface = serde_json::from_value(value).expect("surface");
    assert_eq!(
        surface.slot,
        UiSlot::Named {
            name: "left_rail".to_owned()
        }
    );
    assert_eq!(surface.priority, 100);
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

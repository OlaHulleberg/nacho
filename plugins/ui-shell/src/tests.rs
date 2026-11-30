use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Mutex;

use nacho_contracts::services;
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
    calls: Mutex<Vec<String>>,
    emitted: Mutex<Vec<String>>,
}

impl FakeHost {
    fn handle(&self, service: &str, method: &str, input: Value) -> Result<Value, HostError> {
        match (service, method) {
            (services::STORAGE, "kv_get") => self.kv_get(input),
            (services::STORAGE, "kv_put") => self.kv_put(input),
            (services::UI, "register_provider") => Ok(Value::Null),
            (services::UI, "register_keybindings") => Ok(Value::Null),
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

    fn studio(&self) -> Value {
        self.store
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&("ui_state".to_owned(), "studio".to_owned()))
            .cloned()
            .unwrap_or(Value::Null)
    }

    fn calls(&self) -> Vec<String> {
        self.calls
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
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
fn render(host: &FakeHost) -> Value {
    block_on(api::dispatch(host, SERVICE, "render_ui", Value::Null)).unwrap()
}

#[allow(clippy::unwrap_used)]
fn action(host: &FakeHost, action_id: &str, payload: Value) -> UiActionRes {
    let request = json!({
        "surface_id": "window",
        "plugin_id": "nacho.ui.shell",
        "service": SERVICE,
        "action_id": action_id,
        "payload": payload,
    });
    let value = block_on(api::dispatch(host, SERVICE, "ui_action", request)).unwrap();
    serde_json::from_value(value).unwrap()
}

fn slots(root: &Value) -> Vec<String> {
    let mut found = Vec::new();
    collect_slots(&root["root"], &mut found);
    found
}

fn collect_slots(node: &Value, found: &mut Vec<String>) {
    if let Some(slot) = node.get("slot").and_then(Value::as_str) {
        found.push(slot.to_owned());
    }
    if let Some(children) = node.get("children").and_then(Value::as_array) {
        for child in children {
            collect_slots(child, found);
        }
    }
}

#[test]
fn mount_registers_window_root_provider() {
    let host = FakeHost::default();
    block_on(api::mount(&host)).expect("mount");
    let calls = host.calls();
    assert!(calls.iter().any(|call| call == "service.ui.register_provider"));
    assert!(calls.iter().any(|call| call == "service.ui.set_layout_patch"));
}

#[test]
fn render_uses_shell_stage_slots_and_defaults_drawer_open() {
    let host = FakeHost::default();
    let root = render(&host);
    assert_eq!(slots(&root), vec!["left_rail", "center_stage", "status_bar"]);
    let closed = action(&host, "toggle_panel", Value::Null);
    assert!(closed.ok);
    assert_eq!(host.studio()["drawer"], "closed");
    let reopened = action(&host, "toggle_panel", Value::Null);
    assert!(reopened.ok);
    assert_eq!(host.studio()["drawer"], "changes");
}

#[test]
fn set_view_persists_active_view() {
    let host = FakeHost::default();
    action(&host, "set_view", json!({ "view": "plugins" }));
    let root = render(&host);
    assert_eq!(slots(&root), vec!["left_rail", "center_stage", "status_bar"]);
    assert_eq!(host.studio()["active_view"], "plugins");
}

#[test]
fn toggle_sidebar_persists_and_emits() {
    let host = FakeHost::default();
    let response = action(&host, "toggle_sidebar", Value::Null);
    assert!(response.ok);
    assert_eq!(host.studio()["sidebar_open"], json!(false));
    assert_eq!(host.emitted(), vec![topics::UI_UPDATED.to_owned()]);
}

#[test]
fn toggle_drawer_opens_and_closes_and_returns_to_chat() {
    let host = FakeHost::default();
    action(&host, "set_view", json!({ "view": "plugins" }));
    action(&host, "toggle_drawer", json!({ "drawer": "files" }));
    assert_eq!(host.studio()["drawer"], "files");
    assert_eq!(host.studio()["active_view"], "chat");
    action(&host, "toggle_drawer", json!({ "drawer": "files" }));
    assert_eq!(host.studio()["drawer"], "closed");
}

#[test]
fn close_drawer_and_dismiss_banner_reset_state() {
    let host = FakeHost::default();
    action(&host, "close_drawer", Value::Null);
    assert_eq!(host.studio()["drawer"], "closed");
    action(&host, "dismiss_banner", Value::Null);
    assert!(host.studio()["status_banner"].is_null());
    assert_eq!(host.emitted().len(), 2);
}

#[test]
fn reject_unknown_view() {
    let host = FakeHost::default();
    let response = action(&host, "set_view", json!({ "view": "nope" }));
    assert!(!response.ok);
}

#[test]
fn render_returns_ui_surface() {
    let host = FakeHost::default();
    let value = block_on(api::dispatch(&host, SERVICE, "render_ui", Value::Null)).expect("render");
    let surface: UiSurface = serde_json::from_value(value).expect("surface");
    assert_eq!(surface.slot, UiSlot::WindowRoot);
    assert_eq!(surface.priority, 100);
}
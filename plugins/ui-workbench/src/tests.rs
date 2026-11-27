use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Mutex;

use nacho_contracts::marketplace::InstalledRecord;
use nacho_contracts::protocol::PluginUnloadReq;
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
    files: Mutex<BTreeMap<String, String>>,
    unloaded: Mutex<Vec<String>>,
    calls: Mutex<Vec<String>>,
    emitted: Mutex<Vec<String>>,
}

impl FakeHost {
    fn handle(&self, service: &str, method: &str, input: Value) -> Result<Value, HostError> {
        match (service, method) {
            (services::STORAGE, "kv_get") => self.kv_get(input),
            (services::STORAGE, "kv_put") => self.kv_put(input),
            (services::KERNEL_CONTROL, "status") => Ok(status()),
            (services::KERNEL_CONTROL, "unload_plugin") => self.unload(input),
            (services::WORKSPACE, "snapshot") => self.snapshot(),
            (services::MARKETPLACE, "version") => Ok(json!({ "version": "0.4.2" })),
            (services::MARKETPLACE, "list_installed") => self.installed(),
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

    fn unload(&self, input: Value) -> Result<Value, HostError> {
        let request: PluginUnloadReq = decode(input)?;
        self.unloaded
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(request.plugin_id);
        Ok(Value::Null)
    }

    fn snapshot(&self) -> Result<Value, HostError> {
        let files = self
            .files
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        Ok(json!({ "files": files }))
    }

    fn installed(&self) -> Result<Value, HostError> {
        let record = InstalledRecord {
            id: "nacho.llm".to_owned(),
            version: "0.1.0".to_owned(),
            sha256: "abc".to_owned(),
            source_url: "registry/nacho.llm.wasm".to_owned(),
        };
        Ok(json!({ "installed": vec![record] }))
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
        "surface_id": "right-drawer",
        "plugin_id": "nacho.ui.workbench",
        "service": SERVICE,
        "action_id": action_id,
        "payload": payload,
    });
    let value = block_on(api::dispatch(host, SERVICE, "ui_action", request)).unwrap();
    serde_json::from_value(value).unwrap()
}

fn status() -> Value {
    json!({
        "plugins": [
            {
                "id": "nacho.ui.shell",
                "version": "0.1.0",
                "provides": ["service.ui.shell"],
                "state": "Active"
            },
            {
                "id": "nacho.llm",
                "version": "0.2.0",
                "provides": ["service.llm"],
                "state": { "Pending": { "missing": ["service.http"] } }
            }
        ]
    })
}

#[test]
fn mount_registers_right_drawer_provider() {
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
fn plugins_drawer_lists_status_rows() {
    let host = FakeHost::default();
    host.seed_studio(json!({ "drawer": "plugins" }));
    let tree = render(&host);
    assert!(tree.contains("2 plugins · 1 active"));
    assert!(tree.contains("nacho.ui.shell"));
    assert!(tree.contains("service.llm"));
    assert!(tree.contains("\"checked\":true"));
}

#[test]
fn files_drawer_renders_sizes_and_diff() {
    let host = FakeHost::default();
    host.seed_studio(json!({
        "drawer": "files",
        "selected_session_id": "sess-1",
        "selected_file": "hello.txt",
    }));
    host.files
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .insert("hello.txt".to_owned(), "hi\nthere".to_owned());
    let tree = render(&host);
    assert!(tree.contains("8B"));
    assert!(tree.contains("\"diff_view\""));
    assert!(tree.contains("\"line_no\":1"));
    assert!(tree.contains("+2"));
}

#[test]
fn select_file_persists_and_emits() {
    let host = FakeHost::default();
    let response = action(&host, "select_file", json!({ "path": "src/main.rs" }));
    assert!(response.ok);
    assert_eq!(host.studio()["selected_file"], "src/main.rs");
    assert_eq!(host.emitted(), vec![topics::UI_UPDATED.to_owned()]);
}

#[test]
fn toggle_off_unloads_plugin() {
    let host = FakeHost::default();
    let response = action(
        &host,
        "toggle_plugin",
        json!({ "plugin_id": "nacho.llm", "checked": false }),
    );
    assert!(response.ok);
    let unloaded = host
        .unloaded
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    assert_eq!(unloaded, vec!["nacho.llm".to_owned()]);
    assert_eq!(host.emitted(), vec![topics::UI_UPDATED.to_owned()]);
}

#[test]
fn marketplace_drawer_shows_version_and_installed() {
    let host = FakeHost::default();
    host.seed_studio(json!({ "drawer": "marketplace" }));
    let tree = render(&host);
    assert!(tree.contains("v0.4.2"));
    assert!(tree.contains("nacho.llm"));
    assert!(tree.contains("Refresh"));
}

#[test]
fn render_returns_ui_surface() {
    let host = FakeHost::default();
    let value = block_on(api::dispatch(&host, SERVICE, "render_ui", Value::Null)).expect("render");
    let surface: UiSurface = serde_json::from_value(value).expect("surface");
    assert_eq!(
        surface.slot,
        UiSlot::Named {
            name: "right_drawer".to_owned()
        }
    );
    assert_eq!(surface.priority, 100);
}

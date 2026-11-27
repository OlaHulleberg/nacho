use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Mutex;

use nacho_contracts::services;
use nacho_contracts::storage::{
    KvDeleteReq, KvEntry, KvListReq, KvListRes, KvPutReq,
};
use nacho_contracts::topics;
use nacho_contracts::ui::{
    LayoutPatch, SetLayoutPatchReq, SetThemePatchReq, ThemePatch, UiNode, UiSlot, UiSnapshot,
    UiSurface, UiTone,
};
use serde_json::{Value, json};

use crate::api;
use crate::host::{Host, HostError, HostFuture};

type Store = BTreeMap<String, BTreeMap<String, Value>>;
type Plugins = BTreeMap<String, Value>;

#[derive(Default)]
struct FakeHost {
    storage: Mutex<Store>,
    emitted: Mutex<Vec<String>>,
    plugins: Mutex<Option<Plugins>>,
    action_input: Mutex<Option<Value>>,
}

impl FakeHost {
    fn active_plugins(&self, plugins: Plugins) {
        *self.recovered() = Some(plugins);
    }

    fn recovered(&self) -> std::sync::MutexGuard<'_, Option<Plugins>> {
        self.plugins
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    fn store(&self) -> std::sync::MutexGuard<'_, Store> {
        self.storage
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    fn handle(&self, service: &str, method: &str, input: Value) -> Result<Value, HostError> {
        match (service, method) {
            (services::STORAGE, "kv_put") => self.kv_put(input),
            (services::STORAGE, "kv_list") => self.kv_list(input),
            (services::STORAGE, "kv_delete") => self.kv_delete(input),
            (services::KERNEL_CONTROL, "status") => self.kernel_status(),
            (_, "ui_action") => self.ui_action(input),
            _ => Err(HostError::new("unknown", "unknown call")),
        }
    }

    fn kv_put(&self, input: Value) -> Result<Value, HostError> {
        let request: KvPutReq = decode(input)?;
        self.store()
            .entry(request.namespace)
            .or_default()
            .insert(request.key, request.value);
        Ok(Value::Null)
    }

    fn kv_list(&self, input: Value) -> Result<Value, HostError> {
        let request: KvListReq = decode(input)?;
        let entries = self
            .store()
            .get(&request.namespace)
            .map(|bucket| {
                bucket
                    .iter()
                    .filter(|(key, _)| key.starts_with(&request.prefix))
                    .map(|(key, value)| KvEntry {
                        key: key.clone(),
                        value: value.clone(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(encode(&KvListRes { entries }))
    }

    fn kv_delete(&self, input: Value) -> Result<Value, HostError> {
        let request: KvDeleteReq = decode(input)?;
        if let Some(bucket) = self.store().get_mut(&request.namespace) {
            bucket.remove(&request.key);
        }
        Ok(Value::Null)
    }

    fn kernel_status(&self) -> Result<Value, HostError> {
        let recovered = self.recovered();
        let plugins = recovered
            .as_ref()
            .ok_or_else(|| HostError::new("unavailable", "kernel control unavailable"))?;
        let entries: Vec<Value> = plugins
            .iter()
            .map(|(id, state)| json!({ "id": id, "state": state }))
            .collect();
        Ok(json!({ "plugins": entries }))
    }

    fn ui_action(&self, input: Value) -> Result<Value, HostError> {
        *self
            .action_input
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(input);
        Ok(json!({ "ok": true, "message": "done", "data": { "echo": 1 } }))
    }

    fn emitted_topics(&self) -> Vec<String> {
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

#[allow(clippy::unwrap_used)]
fn encode<T: serde::Serialize>(value: &T) -> Value {
    serde_json::to_value(value).unwrap()
}

fn decode<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, HostError> {
    serde_json::from_value(value).map_err(|error| HostError::new("decode", error.to_string()))
}

#[allow(clippy::unwrap_used)]
fn call(host: &FakeHost, method: &str, input: Value) -> Value {
    block_on(api::dispatch(host, services::UI, method, input)).unwrap()
}

#[allow(clippy::unwrap_used)]
fn snapshot(host: &FakeHost) -> UiSnapshot {
    serde_json::from_value(call(host, "get_snapshot", Value::Null)).unwrap()
}

fn surface(id: &str, plugin_id: &str, priority: i32) -> UiSurface {
    UiSurface {
        id: id.to_owned(),
        plugin_id: plugin_id.to_owned(),
        service: "service.demo".to_owned(),
        slot: UiSlot::StatusBar,
        priority,
        root: UiNode::Text {
            value: "hello".to_owned(),
            tone: UiTone::Default,
            bold: false,
        },
    }
}

fn register(host: &FakeHost, item: &UiSurface) {
    call(host, "register_surface", encode(item));
}

fn theme(host: &FakeHost, plugin_id: &str, priority: i32, patch: ThemePatch) {
    let request = SetThemePatchReq {
        plugin_id: plugin_id.to_owned(),
        priority,
        patch,
    };
    call(host, "set_theme_patch", encode(&request));
}

fn layout(host: &FakeHost, plugin_id: &str, priority: i32, patch: LayoutPatch) {
    let request = SetLayoutPatchReq {
        plugin_id: plugin_id.to_owned(),
        priority,
        patch,
    };
    call(host, "set_layout_patch", encode(&request));
}

fn accent(value: &str) -> ThemePatch {
    ThemePatch {
        accent: Some(value.to_owned()),
        ..ThemePatch::default()
    }
}

fn active(host: &FakeHost, plugin_id: &str) {
    host.active_plugins(BTreeMap::from([(
        plugin_id.to_owned(),
        json!("Active"),
    )]));
}

#[test]
fn registration_sorts_surfaces_and_emits() {
    let host = FakeHost::default();
    active(&host, "demo");
    register(&host, &surface("b", "demo", 5));
    register(&host, &surface("c", "demo", 1));
    register(&host, &surface("a", "demo", 1));
    let snapshot = snapshot(&host);
    let ids: Vec<&str> = snapshot.surfaces.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(ids, vec!["a", "c", "b"]);
    assert!(
        host.emitted_topics()
            .iter()
            .all(|topic| topic == topics::UI_UPDATED)
    );
    assert!(host.emitted_topics().len() >= 3);
}

#[test]
fn theme_patches_merge_in_priority_order() {
    let host = FakeHost::default();
    host.active_plugins(BTreeMap::from([
        ("low".to_owned(), json!("Active")),
        ("high".to_owned(), json!("Active")),
    ]));
    let mut base = accent("#111111");
    base.canvas = Some("#000000".to_owned());
    theme(&host, "low", 0, base);
    let mut top = accent("#222222");
    top.text = Some("#ffffff".to_owned());
    theme(&host, "high", 10, top);
    let snapshot = snapshot(&host);
    assert_eq!(snapshot.theme.accent.as_deref(), Some("#222222"));
    assert_eq!(snapshot.theme.canvas.as_deref(), Some("#000000"));
    assert_eq!(snapshot.theme.text.as_deref(), Some("#ffffff"));
    assert_eq!(snapshot.theme.warning, None);
}

#[test]
fn layout_patches_merge_in_priority_order() {
    let host = FakeHost::default();
    host.active_plugins(BTreeMap::from([
        ("low".to_owned(), json!("Active")),
        ("high".to_owned(), json!("Active")),
    ]));
    layout(
        &host,
        "low",
        0,
        LayoutPatch {
            show_sidebar: Some(true),
            sidebar_width: Some(200),
            ..LayoutPatch::default()
        },
    );
    layout(
        &host,
        "high",
        10,
        LayoutPatch {
            sidebar_width: Some(320),
            show_inspector: Some(true),
            ..LayoutPatch::default()
        },
    );
    let snapshot = snapshot(&host);
    assert_eq!(snapshot.layout.show_sidebar, Some(true));
    assert_eq!(snapshot.layout.show_inspector, Some(true));
    assert_eq!(snapshot.layout.sidebar_width, Some(320));
}

#[test]
fn unregister_removes_surfaces_and_patches() {
    let host = FakeHost::default();
    host.active_plugins(BTreeMap::from([
        ("demo".to_owned(), json!("Active")),
        ("other".to_owned(), json!("Active")),
    ]));
    register(&host, &surface("demo-1", "demo", 0));
    register(&host, &surface("demo-2", "demo", 1));
    register(&host, &surface("other-1", "other", 2));
    theme(&host, "demo", 0, accent("#123456"));
    layout(
        &host,
        "demo",
        0,
        LayoutPatch {
            show_inspector: Some(true),
            ..LayoutPatch::default()
        },
    );
    let request = nacho_contracts::ui::UnregisterPluginUiReq {
        plugin_id: "demo".to_owned(),
    };
    call(&host, "unregister_plugin", encode(&request));
    let snapshot = snapshot(&host);
    assert_eq!(snapshot.surfaces.len(), 1);
    assert_eq!(snapshot.surfaces[0].id, "other-1");
    assert_eq!(snapshot.theme.accent, None);
    assert_eq!(snapshot.layout.show_inspector, None);
}

#[test]
fn snapshot_filters_inactive_plugins() {
    let host = FakeHost::default();
    host.active_plugins(BTreeMap::from([
        ("demo".to_owned(), json!("Active")),
        (
            "ghost".to_owned(),
            json!({ "Pending": { "missing": ["service.storage"] } }),
        ),
    ]));
    register(&host, &surface("demo-1", "demo", 0));
    register(&host, &surface("ghost-1", "ghost", 1));
    theme(&host, "demo", 0, accent("#aaaaaa"));
    theme(&host, "ghost", 5, accent("#bbbbbb"));
    let snapshot = snapshot(&host);
    assert_eq!(snapshot.surfaces.len(), 1);
    assert_eq!(snapshot.surfaces[0].plugin_id, "demo");
    assert_eq!(snapshot.theme.accent.as_deref(), Some("#aaaaaa"));
}

#[test]
fn snapshot_keeps_entries_when_kernel_control_is_missing() {
    let host = FakeHost::default();
    register(&host, &surface("demo-1", "demo", 0));
    register(&host, &surface("ghost-1", "ghost", 1));
    let snapshot = snapshot(&host);
    assert_eq!(snapshot.surfaces.len(), 2);
}

#[test]
fn dispatch_action_forwards_and_emits() {
    let host = FakeHost::default();
    let request = nacho_contracts::ui::UiActionReq {
        surface_id: "demo-1".to_owned(),
        plugin_id: "demo".to_owned(),
        service: "service.demo".to_owned(),
        action_id: "refresh".to_owned(),
        payload: json!({ "value": 1 }),
    };
    let response = call(&host, "dispatch_action", encode(&request));
    let parsed: nacho_contracts::ui::UiActionRes = serde_json::from_value(response).unwrap();
    assert!(parsed.ok);
    assert_eq!(parsed.message.as_deref(), Some("done"));
    let forwarded = host
        .action_input
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
        .unwrap();
    assert_eq!(forwarded["action_id"], "refresh");
    assert_eq!(host.emitted_topics(), vec![topics::UI_UPDATED]);
}
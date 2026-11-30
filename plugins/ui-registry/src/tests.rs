use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Mutex;

use nacho_contracts::services;
use nacho_contracts::storage::{KvDeleteReq, KvEntry, KvListReq, KvListRes, KvPutReq};
use nacho_contracts::topics;
use nacho_contracts::ui::{
    LayoutPatch, NodeStyle, RegisterUiProviderReq, SetLayoutPatchReq, SetThemePatchReq, ThemePatch,
    UiNode, UiSlot, UiSnapshot, UiSurface, UiTone,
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
    renders: Mutex<BTreeMap<String, Value>>,
    rendered_services: Mutex<Vec<String>>,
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
            (_, "render_ui") => self.render_ui(service),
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

    fn render_ui(&self, service: &str) -> Result<Value, HostError> {
        self.rendered_services
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(service.to_owned());
        match self
            .renders
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(service)
        {
            Some(value) => Ok(value.clone()),
            None => Err(HostError::new("render_failed", "provider failed")),
        }
    }

    fn rendered_services(&self) -> Vec<String> {
        self.rendered_services
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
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

fn slot_surface(id: &str, plugin_id: &str, slot: UiSlot, priority: i32, root: UiNode) -> UiSurface {
    UiSurface {
        id: id.to_owned(),
        plugin_id: plugin_id.to_owned(),
        service: "service.demo".to_owned(),
        slot,
        priority,
        root,
    }
}

fn text(value: &str) -> UiNode {
    UiNode::Text {
        value: value.to_owned(),
        tone: UiTone::Default,
        bold: false,
    }
}

fn named(name: &str) -> UiSlot {
    UiSlot::Named {
        name: name.to_owned(),
    }
}

fn provider(host: &FakeHost, id: &str, service: &str, slot: UiSlot, priority: i32) {
    let request = RegisterUiProviderReq {
        id: id.to_owned(),
        plugin_id: "shell".to_owned(),
        service: service.to_owned(),
        slot,
        priority,
    };
    call(host, "register_provider", encode(&request));
}

#[allow(clippy::unwrap_used)]
fn render(host: &FakeHost, service: &str, surface: &UiSurface) {
    host.renders
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .insert(service.to_owned(), encode(surface));
}

fn node_depth(node: &UiNode) -> usize {
    let children: &[UiNode] = match node {
        UiNode::Box { children, .. }
        | UiNode::Scroll { children, .. }
        | UiNode::Column { children, .. }
        | UiNode::Row { children, .. }
        | UiNode::Card { children, .. }
        | UiNode::Collapsible { children, .. } => children,
        UiNode::Composer {
            bottom_left,
            bottom_right,
            ..
        } => {
            let left = bottom_left.iter().map(node_depth).max().unwrap_or(0);
            let right = bottom_right.iter().map(node_depth).max().unwrap_or(0);
            return 1 + left.max(right);
        }
        _ => return 1,
    };
    1 + children.iter().map(node_depth).max().unwrap_or(0)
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
    host.active_plugins(BTreeMap::from([(plugin_id.to_owned(), json!("Active"))]));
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

#[allow(clippy::unwrap_used)]
#[test]
fn dynamic_provider_resolves_window_root_and_nested_slots() {
    let host = FakeHost::default();
    active(&host, "shell");
    provider(&host, "root", "service.root", UiSlot::WindowRoot, 0);
    provider(&host, "inner", "service.inner", named("inner"), 0);
    let root = UiNode::Column {
        gap: 0,
        children: vec![UiNode::SlotRef {
            slot: "inner".to_owned(),
        }],
    };
    render(
        &host,
        "service.root",
        &slot_surface("root", "shell", UiSlot::WindowRoot, 0, root),
    );
    let inner = UiNode::Column {
        gap: 2,
        children: vec![text("nested")],
    };
    render(
        &host,
        "service.inner",
        &slot_surface("inner", "shell", named("inner"), 0, inner),
    );
    let snapshot = snapshot(&host);
    assert_eq!(
        snapshot.root,
        Some(UiNode::Column {
            gap: 0,
            children: vec![UiNode::Column {
                gap: 2,
                children: vec![text("nested")],
            }],
        })
    );
    let rendered = host.rendered_services();
    assert!(rendered.contains(&"service.root".to_owned()));
    assert!(rendered.contains(&"service.inner".to_owned()));
    assert_eq!(snapshot.surfaces.len(), 2);
}

#[test]
fn unmounted_slot_provider_is_not_rendered() {
    let host = FakeHost::default();
    active(&host, "shell");
    provider(&host, "root", "service.root", UiSlot::WindowRoot, 0);
    provider(&host, "visible", "service.visible", named("visible"), 0);
    provider(&host, "hidden", "service.hidden", named("hidden"), 0);
    let root = UiNode::Column {
        gap: 0,
        children: vec![UiNode::SlotRef {
            slot: "visible".to_owned(),
        }],
    };
    render(
        &host,
        "service.root",
        &slot_surface("root", "shell", UiSlot::WindowRoot, 0, root),
    );
    render(
        &host,
        "service.visible",
        &slot_surface("visible", "shell", named("visible"), 0, text("shown")),
    );
    render(
        &host,
        "service.hidden",
        &slot_surface("hidden", "shell", named("hidden"), 0, text("skipped")),
    );
    let _ = snapshot(&host);
    let rendered = host.rendered_services();
    assert!(rendered.contains(&"service.root".to_owned()));
    assert!(rendered.contains(&"service.visible".to_owned()));
    assert!(!rendered.contains(&"service.hidden".to_owned()));
}

#[allow(clippy::unwrap_used)]
#[test]
fn slot_resolution_stops_at_max_depth() {
    let host = FakeHost::default();
    active(&host, "shell");
    provider(&host, "root", "service.root", UiSlot::WindowRoot, 0);
    let root = UiNode::SlotRef {
        slot: "loop".to_owned(),
    };
    render(
        &host,
        "service.root",
        &slot_surface("root", "shell", UiSlot::WindowRoot, 0, root),
    );
    let loop_root = UiNode::Box {
        style: NodeStyle::default(),
        children: vec![UiNode::SlotRef {
            slot: "loop".to_owned(),
        }],
    };
    register(
        &host,
        &slot_surface("loop", "shell", named("loop"), 0, loop_root),
    );
    let snapshot = snapshot(&host);
    let root = snapshot.root.as_ref().unwrap();
    assert_eq!(node_depth(root), crate::snapshot::MAX_SLOT_DEPTH + 1);
}

#[test]
fn failing_provider_is_isolated() {
    let host = FakeHost::default();
    active(&host, "shell");
    provider(&host, "broken", "service.broken", UiSlot::WindowRoot, 0);
    provider(&host, "good", "service.good", named("panel"), 0);
    let good = slot_surface("good", "shell", named("panel"), 0, text("ok"));
    render(&host, "service.good", &good);
    register(&host, &surface("static", "shell", 1));
    let snapshot = snapshot(&host);
    assert_eq!(snapshot.surfaces.len(), 2);
    assert_eq!(snapshot.root, None);
}

#[test]
fn unregister_removes_provider_and_rendered_surface() {
    let host = FakeHost::default();
    active(&host, "shell");
    provider(&host, "root", "service.root", UiSlot::WindowRoot, 0);
    let root = slot_surface("root", "shell", UiSlot::WindowRoot, 0, text("root"));
    render(&host, "service.root", &root);
    assert_eq!(snapshot(&host).surfaces.len(), 1);
    let request = nacho_contracts::ui::UnregisterPluginUiReq {
        plugin_id: "shell".to_owned(),
    };
    call(&host, "unregister_plugin", encode(&request));
    let snapshot = snapshot(&host);
    assert!(snapshot.surfaces.is_empty());
    assert_eq!(snapshot.root, None);
}

#[test]
fn inactive_provider_is_not_rendered() {
    let host = FakeHost::default();
    host.active_plugins(BTreeMap::from([("shell".to_owned(), json!("Inactive"))]));
    provider(&host, "root", "service.root", UiSlot::WindowRoot, 0);
    let root = slot_surface("root", "shell", UiSlot::WindowRoot, 0, text("root"));
    render(&host, "service.root", &root);
    let snapshot = snapshot(&host);
    assert!(snapshot.surfaces.is_empty());
    assert_eq!(snapshot.root, None);
    assert!(host.rendered_services().is_empty());
}

#[test]
fn theme_patches_merge_extended_fields() {
    let host = FakeHost::default();
    host.active_plugins(BTreeMap::from([
        ("low".to_owned(), json!("Active")),
        ("high".to_owned(), json!("Active")),
    ]));
    theme(
        &host,
        "low",
        0,
        ThemePatch {
            hover: Some("#111111".to_owned()),
            code_bg: Some("#222222".to_owned()),
            user_bubble: Some("#333333".to_owned()),
            ..ThemePatch::default()
        },
    );
    theme(
        &host,
        "high",
        10,
        ThemePatch {
            hover: Some("#aaaaaa".to_owned()),
            user_bubble: Some("#bbbbbb".to_owned()),
            ..ThemePatch::default()
        },
    );
    let snapshot = snapshot(&host);
    assert_eq!(snapshot.theme.hover.as_deref(), Some("#aaaaaa"));
    assert_eq!(snapshot.theme.code_bg.as_deref(), Some("#222222"));
    assert_eq!(snapshot.theme.user_bubble.as_deref(), Some("#bbbbbb"));
}

#[test]
fn empty_additive_slot_refs_are_omitted_until_populated() {
    let host = FakeHost::default();
    active(&host, "shell");
    let root = UiNode::Column {
        gap: 4,
        children: vec![
            text("body"),
            UiNode::SlotRef {
                slot: "status_bar".to_owned(),
            },
        ],
    };
    register(&host, &slot_surface("root", "shell", UiSlot::WindowRoot, 0, root));
    let before = snapshot(&host);
    match before.root {
        Some(UiNode::Column { children, .. }) => assert_eq!(children.len(), 1),
        other => panic!("unexpected root: {other:?}"),
    }
    register(
        &host,
        &slot_surface("bar", "shell", named("status_bar"), 0, text("ready")),
    );
    let after = snapshot(&host);
    match after.root {
        Some(UiNode::Column { children, .. }) => assert_eq!(children.len(), 2),
        other => panic!("unexpected root: {other:?}"),
    }
}

#[test]
fn keybindings_sort_by_priority_and_filter_inactive_plugins() {
    let host = FakeHost::default();
    host.active_plugins(BTreeMap::from([
        ("low".to_owned(), json!("Active")),
        ("high".to_owned(), json!("Active")),
        ("off".to_owned(), json!("Disabled")),
    ]));
    for (plugin, priority) in [("low", 1), ("high", 10), ("off", 50)] {
        let req = nacho_contracts::ui::RegisterKeybindingsReq {
            plugin_id: plugin.to_owned(),
            bindings: vec![nacho_contracts::ui::UiKeybinding {
                id: format!("{plugin}-kb"),
                plugin_id: String::new(),
                chord: "j".to_owned(),
                scope: nacho_contracts::ui::KeybindingScope::OutsideInputs,
                service: format!("service.{plugin}"),
                action_id: "next".to_owned(),
                payload: json!({}),
                priority,
            }],
        };
        call(&host, "register_keybindings", encode(&req));
    }
    let snap = snapshot(&host);
    assert_eq!(snap.keybindings.len(), 2);
    assert_eq!(snap.keybindings[0].id, "high-kb");
    assert_eq!(snap.keybindings[1].id, "low-kb");
}

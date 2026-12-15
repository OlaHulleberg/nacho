use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Mutex;

use nacho_contracts::services;
use nacho_contracts::storage::{KvDeleteReq, KvGetReq, KvListReq, KvPutReq};
use nacho_contracts::topics;
use nacho_contracts::ui::{UiActionRes, UiNode, UiSurface, UiTone};
use serde_json::{Value, json};

use crate::api;
use crate::extensions::{ListExtensionsRes, RenderSlotRes};
use crate::host::{Host, HostError, HostFuture};
use crate::manifest::SERVICE;

#[derive(Default)]
struct FakeHost {
    store: Mutex<BTreeMap<(String, String), Value>>,
    renders: Mutex<BTreeMap<String, Value>>,
    active: Mutex<Option<BTreeMap<String, Value>>>,
    calls: Mutex<Vec<String>>,
    emitted: Mutex<Vec<String>>,
}

impl FakeHost {
    fn handle(&self, service: &str, method: &str, input: Value) -> Result<Value, HostError> {
        match (service, method) {
            (services::STORAGE, "kv_get") => self.kv_get(input),
            (services::STORAGE, "kv_put") => self.kv_put(input),
            (services::STORAGE, "kv_delete") => self.kv_delete(input),
            (services::STORAGE, "kv_list") => self.kv_list(input),
            (services::KERNEL_CONTROL, "status") => self.kernel_status(),
            (services::KERNEL_CONTROL, "call_parallel") => {
                Err(HostError::new("unknown_method", method))
            }
            (services::UI, "register_provider") => Ok(Value::Null),
            (services::UI, "register_keybindings") => Ok(Value::Null),
            (services::UI, "set_layout_patch") => Ok(Value::Null),
            (svc, "render_ui") => self
                .renders
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .get(svc)
                .cloned()
                .ok_or_else(|| HostError::new("render_failed", format!("no mock for {svc}"))),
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

    fn kv_delete(&self, input: Value) -> Result<Value, HostError> {
        let request: KvDeleteReq = decode(input)?;
        self.store
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&(request.namespace, request.key));
        Ok(Value::Null)
    }

    fn kv_list(&self, input: Value) -> Result<Value, HostError> {
        let request: KvListReq = decode(input)?;
        let store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        let entries: Vec<Value> = store
            .iter()
            .filter(|((ns, key), _)| ns == &request.namespace && key.starts_with(&request.prefix))
            .map(|((_, key), value)| json!({ "key": key, "value": value }))
            .collect();
        Ok(json!({ "entries": entries }))
    }

    fn kernel_status(&self) -> Result<Value, HostError> {
        let active = self.active.lock().unwrap_or_else(|error| error.into_inner());
        let Some(map) = active.as_ref() else {
            return Err(HostError::new("service_not_found", "no kernel_control"));
        };
        let plugins: Vec<Value> = map
            .iter()
            .map(|(id, state)| json!({ "id": id, "state": state }))
            .collect();
        Ok(json!({ "plugins": plugins }))
    }

    fn set_active(&self, entries: BTreeMap<String, Value>) {
        *self.active.lock().unwrap_or_else(|error| error.into_inner()) = Some(entries);
    }

    fn mock_render(&self, service: &str, surface: &UiSurface) {
        let val = serde_json::to_value(surface).unwrap_or(Value::Null);
        self.renders
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(service.to_owned(), val);
    }

    fn studio(&self) -> Value {
        self.store
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&("ui_state".to_owned(), "studio".to_owned()))
            .cloned()
            .unwrap_or(Value::Null)
    }

    fn set_direct_view(&self, view: &str) {
        self.store
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(
                ("ui_state".to_owned(), "studio".to_owned()),
                json!({ "active_view": view }),
            );
    }

    fn previous_view(&self) -> Value {
        self.store
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&("ui_state".to_owned(), "previous_view".to_owned()))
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
fn call_shell(host: &FakeHost, method: &str, input: Value) -> Value {
    block_on(api::dispatch(host, SERVICE, method, input)).unwrap()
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
    let value = call_shell(host, "ui_action", request);
    serde_json::from_value(value).unwrap()
}

fn text_node(value: &str) -> UiNode {
    UiNode::Text {
        value: value.to_owned(),
        tone: UiTone::Default,
        bold: false,
    }
}

#[test]
fn mount_registers_window_root_provider() {
    let host = FakeHost::default();
    block_on(api::mount(&host, true)).expect("mount");
    let calls = host.calls();
    assert!(calls.iter().any(|call| call == "service.ui.register_provider"));
    assert!(calls.iter().any(|call| call == "service.ui.set_layout_patch"));
}

#[test]
fn render_composes_registered_slots_and_toggles_panel() {
    let host = FakeHost::default();
    call_shell(
        &host,
        "register_slot_provider",
        json!({
            "id": "left",
            "plugin_id": "sidebar",
            "service": "service.sidebar",
            "slot": "left_rail",
            "priority": 10
        }),
    );
    host.mock_render(
        "service.sidebar",
        &UiSurface {
            id: "left".to_owned(),
            plugin_id: "sidebar".to_owned(),
            service: "service.sidebar".to_owned(),
            priority: 10,
            root: text_node("sidebar-body"),
        },
    );
    call_shell(
        &host,
        "register_slot_surface",
        json!({
            "id": "bar",
            "plugin_id": "status",
            "service": "service.status",
            "slot": "status_bar",
            "priority": 10,
            "root": { "type": "text", "value": "status-ready" }
        }),
    );
    let rendered = call_shell(&host, "render_ui", Value::Null).to_string();
    assert!(rendered.contains("sidebar-body"));
    assert!(rendered.contains("status-ready"));
    let closed = action(&host, "toggle_panel", Value::Null);
    assert!(closed.ok);
    assert_eq!(host.studio()["drawer"], "closed");
    let reopened = action(&host, "toggle_panel", Value::Null);
    assert!(reopened.ok);
    assert_eq!(host.studio()["drawer"], "changes");
}

#[test]
fn custom_view_renders_and_slot_rendering_returns_nodes() {
    let host = FakeHost::default();
    host.set_active(BTreeMap::from([("ext-a".to_owned(), json!("Active"))]));
    call_shell(
        &host,
        "register_view",
        json!({
            "id": "rooms",
            "plugin_id": "ext-a",
            "title": "Rooms",
            "icon": "message-square",
            "slot": "view:rooms",
            "order": 50
        }),
    );
    call_shell(
        &host,
        "register_slot_surface",
        json!({
            "id": "rooms-surface",
            "plugin_id": "ext-a",
            "slot": "view:rooms",
            "priority": 10,
            "root": { "type": "text", "value": "Rooms View Active" }
        }),
    );
    let sw = action(&host, "set_view", json!({ "view": "rooms" }));
    assert!(sw.ok);
    let rendered = call_shell(&host, "render_ui", Value::Null).to_string();
    assert!(rendered.contains("Rooms View Active"));

    let slot_res: RenderSlotRes = serde_json::from_value(call_shell(
        &host,
        "render_slot",
        json!({ "slot": "view:rooms" }),
    ))
    .expect("slot");
    assert_eq!(slot_res.nodes.len(), 1);
}

#[test]
fn list_extensions_filters_inactive_plugins() {
    let host = FakeHost::default();
    host.set_active(BTreeMap::from([
        ("ext-a".to_owned(), json!("Active")),
        ("ext-off".to_owned(), json!("Disabled")),
    ]));
    call_shell(
        &host,
        "register_settings_section",
        json!({
            "id": "pool",
            "plugin_id": "ext-a",
            "label": "Model Pool",
            "icon": "layers",
            "slot": "settings:pool",
            "order": 60
        }),
    );
    call_shell(
        &host,
        "register_drawer_tab",
        json!({
            "id": "logs",
            "plugin_id": "ext-off",
            "label": "Logs",
            "icon": "terminal",
            "slot": "drawer:logs",
            "order": 40
        }),
    );
    let ext: ListExtensionsRes =
        serde_json::from_value(call_shell(&host, "list_extensions", Value::Null)).expect("ext");
    assert_eq!(ext.settings_sections.len(), 1);
    assert!(ext.drawer_tabs.is_empty());
}

#[test]
fn toggle_sidebar_and_drawer_and_reject_unknown_view() {
    let host = FakeHost::default();
    let response = action(&host, "toggle_sidebar", Value::Null);
    assert!(response.ok);
    assert_eq!(host.studio()["sidebar_open"], json!(false));
    assert_eq!(host.emitted(), vec![topics::UI_UPDATED.to_owned()]);

    assert!(action(&host, "close_drawer", Value::Null).ok);
    assert_eq!(host.studio()["drawer"], "closed");
    action(&host, "set_view", json!({ "view": "plugins" }));
    assert!(action(&host, "toggle_panel", Value::Null).ok);
    assert_eq!(host.studio()["drawer"], "changes");
    assert_eq!(host.studio()["active_view"], "chat");

    action(&host, "dismiss_banner", Value::Null);
    assert!(host.studio()["status_banner"].is_null());

    let bad = action(&host, "set_view", json!({ "view": "nope" }));
    assert!(!bad.ok);
}

#[test]
fn render_returns_pure_root_ui_surface() {
    let host = FakeHost::default();
    let value = call_shell(&host, "render_ui", Value::Null);
    let surface: UiSurface = serde_json::from_value(value).expect("surface");
    assert_eq!(surface.priority, 100);
}

#[test]
fn select_session_shows_it_in_chat_and_refuses_a_missing_id() {
    let host = FakeHost::default();
    action(&host, "set_view", json!({ "view": "plugins" }));
    let response = action(&host, "select_session", json!({ "session_id": "sess-9" }));
    assert!(response.ok);
    assert_eq!(host.studio()["selected_session_id"], "sess-9");
    assert_eq!(host.studio()["active_view"], "chat");
    assert_eq!(host.emitted().last(), Some(&topics::UI_UPDATED.to_owned()));

    let missing = action(&host, "select_session", Value::Null);
    assert!(!missing.ok);
    assert_eq!(host.studio()["selected_session_id"], "sess-9");
}

#[test]
fn overlay_slot_omits_spacer_nodes() {
    let host = FakeHost::default();
    call_shell(
        &host,
        "register_slot_provider",
        json!({
            "id": "overlay-a",
            "plugin_id": "modal-viewer",
            "service": "service.modal_viewer",
            "slot": "overlay",
            "priority": 100
        }),
    );
    host.mock_render(
        "service.modal_viewer",
        &UiSurface {
            id: "overlay-a".to_owned(),
            plugin_id: "modal-viewer".to_owned(),
            service: "service.modal_viewer".to_owned(),
            priority: 100,
            root: UiNode::Spacer,
        },
    );
    let surface: UiSurface =
        serde_json::from_value(call_shell(&host, "render_ui", Value::Null)).expect("surface");
    let UiNode::Box { children, .. } = surface.root else {
        panic!("expected root box");
    };
    assert_eq!(children.len(), 1);
    assert!(!children.iter().any(|n| matches!(n, UiNode::Spacer)));

    host.mock_render(
        "service.modal_viewer",
        &UiSurface {
            id: "overlay-a".to_owned(),
            plugin_id: "modal-viewer".to_owned(),
            service: "service.modal_viewer".to_owned(),
            priority: 100,
            root: UiNode::Overlay {
                id: "mv".to_owned(),
                dim_backdrop: true,
                dismiss: None,
                children: vec![text_node("modal")],
            },
        },
    );
    let surface: UiSurface =
        serde_json::from_value(call_shell(&host, "render_ui", Value::Null)).expect("surface");
    let UiNode::Box { children, .. } = surface.root else {
        panic!("expected root box");
    };
    assert_eq!(children.len(), 2);
    assert!(matches!(children[1], UiNode::Overlay { .. }));
}

#[test]
fn settings_section_replaces_hides_superseded_tabs_until_unregistered() {
    let host = FakeHost::default();
    let _ = call_shell(
        &host,
        "register_settings_section",
        json!({
            "id": "sandboxes",
            "plugin_id": "nacho.sandbox-registry",
            "label": "Sandboxes",
            "icon": "server",
            "slot": "settings:sandboxes",
            "order": 35
        }),
    );
    let _ = call_shell(
        &host,
        "register_settings_section",
        json!({
            "id": "acp-agents",
            "plugin_id": "nacho.acp-remote",
            "label": "ACP Agents",
            "icon": "terminal",
            "slot": "settings:acp-agents",
            "order": 36
        }),
    );
    let _ = call_shell(
        &host,
        "register_settings_section",
        json!({
            "id": "compute",
            "plugin_id": "nacho.ui-compute",
            "label": "Compute",
            "icon": "cpu",
            "slot": "settings:compute",
            "order": 35,
            "replaces": ["sandboxes", "acp-agents"]
        }),
    );
    let ext: crate::extensions::ListExtensionsRes =
        serde_json::from_value(call_shell(&host, "list_extensions", Value::Null)).unwrap();
    let ids: Vec<&str> = ext.settings_sections.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(ids, vec!["compute"]);

    let _ = call_shell(
        &host,
        "unregister_plugin",
        json!({ "plugin_id": "nacho.ui-compute" }),
    );
    let ext_after: crate::extensions::ListExtensionsRes =
        serde_json::from_value(call_shell(&host, "list_extensions", Value::Null)).unwrap();
    let ids_after: Vec<&str> = ext_after
        .settings_sections
        .iter()
        .map(|s| s.id.as_str())
        .collect();
    assert_eq!(ids_after, vec!["sandboxes", "acp-agents"]);
}

fn seeded_slot_cache(center_scoped: bool) -> crate::cache::SlotCache {
    use crate::cache::SlotCache;
    use crate::extensions::{CachedSlotMeta, SlotProvider};

    let mut cache = SlotCache::new();
    let meta = CachedSlotMeta {
        views: Vec::new(),
        providers: vec![
            SlotProvider {
                metadata: Value::Null,
                id: "left".to_owned(),
                plugin_id: "sidebar".to_owned(),
                service: "service.sidebar".to_owned(),
                slot: "left_rail".to_owned(),
                priority: 100,
                scoped_invalidation: true,
            },
            SlotProvider {
                metadata: Value::Null,
                id: "center".to_owned(),
                plugin_id: "conversation".to_owned(),
                service: "service.conversation".to_owned(),
                slot: "center_stage".to_owned(),
                priority: 100,
                scoped_invalidation: center_scoped,
            },
        ],
        surfaces: Vec::new(),
    };
    let v1 = cache.version();
    cache.store_slot(v1, "left_rail", vec![text_node("sidebar-cached")]);
    cache.store_slot(
        v1,
        "center_stage",
        vec![UiNode::Markdown {
            id: "live-tail".to_owned(),
            content: "Hel".to_owned(),
            stream_smooth: true,
        }],
    );
    cache.finish_render(v1, meta);
    cache
}

#[test]
fn slot_cache_preserves_clean_slots_and_applies_live_patches_in_place() {
    use nacho_contracts::ui::{UiPatchEvent, UiPatchOp, UiSlotUpdatedEvent};

    let mut cache = seeded_slot_cache(true);
    assert!(cache.on_stream_event().is_empty());
    assert_eq!(
        cache.slot_if_clean("left_rail"),
        Some(vec![text_node("sidebar-cached")])
    );

    cache.on_patch_event(UiPatchEvent {
        plugin_id: Some("conversation".to_owned()),
        slot_id: Some("center_stage".to_owned()),
        ops: vec![UiPatchOp::SetMarkdownContent {
            id: "live-tail".to_owned(),
            content: "lo".to_owned(),
            append: true,
        }],
    });
    assert_eq!(
        cache.slot_if_clean("center_stage"),
        Some(vec![UiNode::Markdown {
            id: "live-tail".to_owned(),
            content: "Hello".to_owned(),
            stream_smooth: true,
        }])
    );

    cache.on_slot_updated(UiSlotUpdatedEvent {
        plugin_id: Some("conversation".to_owned()),
        surface_id: None,
        slot_id: Some("center_stage".to_owned()),
        session_id: None,
        kind: Some("stream".to_owned()),
    });
    assert!(cache.slot_if_clean("center_stage").is_none());
    assert_eq!(
        cache.slot_if_clean("left_rail"),
        Some(vec![text_node("sidebar-cached")])
    );
}

#[test]
fn stream_during_metadata_reload_prevents_stale_slot_commit() {
    let mut cache = crate::cache::SlotCache::new();
    let version = cache.version();
    cache.on_stream_event();
    cache.store_slot(version, "center_stage", vec![text_node("old draft")]);
    cache.finish_render(version, crate::extensions::CachedSlotMeta {
        views: Vec::new(),
        providers: Vec::new(),
        surfaces: Vec::new(),
    });
    assert!(cache.slot_if_clean("center_stage").is_none());
}

#[test]
fn slot_cache_invalidates_legacy_unscoped_slot_on_stream_events() {
    let mut cache = seeded_slot_cache(false);
    let legacy_dirty = cache.on_stream_event();
    assert_eq!(legacy_dirty, vec!["center_stage".to_owned()]);
    assert!(cache.slot_if_clean("center_stage").is_none());
    assert_eq!(
        cache.slot_if_clean("left_rail"),
        Some(vec![text_node("sidebar-cached")])
    );
}

mod back;
mod composition;

#[test]
fn focus_and_settings_preserve_panel_preferences() {
    let host = FakeHost::default();
    assert!(action(&host, "toggle_focus", Value::Null).ok);
    assert_eq!(host.studio()["focus"], true);
    assert!(action(&host, "close_drawer", Value::Null).ok);
    assert!(host.studio()["focus"].is_null());
    assert_eq!(host.studio()["drawer"], "changes");
    assert_eq!(host.studio()["sidebar_open"], true);
    for tab in ["agents", "appearance"] {
        assert!(action(&host, "set_view", json!({"view":"settings","tab":tab})).ok);
        assert_eq!(host.studio()["settings_tab"], tab);
    }
}

#[test]
fn plugins_view_keeps_left_rail_visible_while_focus_hides_it() {
    let host = FakeHost::default();
    call_shell(
        &host,
        "register_slot_surface",
        json!({
            "id": "left",
            "plugin_id": "sidebar",
            "slot": "left_rail",
            "priority": 10,
            "root": { "type": "text", "value": "main-sidebar" }
        }),
    );
    call_shell(
        &host,
        "register_slot_surface",
        json!({
            "id": "center",
            "plugin_id": "conversation",
            "slot": "center_stage",
            "priority": 10,
            "root": { "type": "text", "value": "main-stage" }
        }),
    );
    assert!(action(&host, "set_view", json!({ "view": "plugins" })).ok);
    let plugins_rendered = call_shell(&host, "render_ui", Value::Null).to_string();
    assert!(plugins_rendered.contains("main-sidebar"));
    assert!(plugins_rendered.contains("main-stage"));

    assert!(action(&host, "set_view", json!({ "view": "chat" })).ok);
    assert!(action(&host, "toggle_focus", Value::Null).ok);
    let focused_rendered = call_shell(&host, "render_ui", Value::Null).to_string();
    assert!(!focused_rendered.contains("main-sidebar"));
    assert!(focused_rendered.contains("main-stage"));
}

#[test]
fn slot_cache_routes_scoped_ui_updated_and_caches_list_extensions() {
    assert_eq!(crate::cache::CACHE_TTL_MS, 60_000);
    let mut cache = seeded_slot_cache(true);
    let meta_version = cache.meta_version();
    cache.store_extensions(meta_version, ListExtensionsRes::default());
    assert!(cache.cached_extensions().is_some());

    cache.on_ui_updated(Some(&json!({ "kind": "state", "slot": "left_rail" })));
    assert!(cache.slot_if_clean("left_rail").is_none());
    assert!(cache.slot_if_clean("center_stage").is_some());
    assert!(cache.cached_meta().is_some());
    assert!(cache.cached_extensions().is_some());

    cache.on_ui_updated(Some(&json!({
        "kind": "action",
        "plugin_id": "nacho.ui.conversation",
        "action_id": "toggle_pin_model"
    })));
    assert!(cache.slot_if_clean("center_stage").is_none());
    assert!(cache.cached_extensions().is_some());

    cache.on_ui_updated(Some(&json!({ "kind": "extensions" })));
    assert!(cache.cached_meta().is_none());
    assert!(cache.cached_extensions().is_none());
}

struct ParallelCapableHost {
    inner: FakeHost,
    parallel_batches: Mutex<Vec<usize>>,
}

impl Host for ParallelCapableHost {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        if service == services::KERNEL_CONTROL && method == "call_parallel" {
            let calls: Vec<nacho_contracts::protocol::ParallelCall> =
                match serde_json::from_value(input) {
                    Ok(calls) => calls,
                    Err(err) => {
                        return Box::pin(
                            async move { Err(HostError::new("decode", err.to_string())) },
                        );
                    }
                };
            self.parallel_batches
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(calls.len());
            let results: Vec<Result<Value, String>> = calls
                .into_iter()
                .map(|call| {
                    self.inner
                        .handle(&call.service, &call.method, call.input)
                        .map_err(|err| err.message)
                })
                .collect();
            return Box::pin(async move {
                serde_json::to_value(results)
                    .map_err(|e| HostError::new("serialize", e.to_string()))
            });
        }
        self.inner.call(service, method, input)
    }

    fn emit<'a>(&'a self, topic: &'a str, data: Value) -> HostFuture<'a, Result<(), HostError>> {
        self.inner.emit(topic, data)
    }
}

#[test]
fn render_slots_fans_out_via_call_parallel_and_falls_back_sequentially() {
    let host = ParallelCapableHost {
        inner: FakeHost::default(),
        parallel_batches: Mutex::new(Vec::new()),
    };
    for (id, service, slot, label) in [
        ("left", "service.left", "left_rail", "left-ok"),
        ("center", "service.center", "center_stage", "center-ok"),
        ("bar", "service.bar", "status_bar", "bar-ok"),
    ] {
        let _ = block_on(api::dispatch(
            &host.inner,
            SERVICE,
            "register_slot_provider",
            json!({
                "id": id,
                "plugin_id": "test",
                "service": service,
                "slot": slot,
                "priority": 10
            }),
        ))
        .expect("register");
        host.inner.mock_render(
            service,
            &UiSurface {
                id: id.into(),
                plugin_id: "test".into(),
                service: service.into(),
                priority: 10,
                root: text_node(label),
            },
        );
    }

    let rendered = block_on(api::dispatch(&host, SERVICE, "render_ui", Value::Null))
        .expect("render parallel")
        .to_string();
    assert!(rendered.contains("left-ok"));
    assert!(rendered.contains("center-ok"));
    assert!(rendered.contains("bar-ok"));
    assert_eq!(
        *host
            .parallel_batches
            .lock()
            .unwrap_or_else(|e| e.into_inner()),
        vec![3]
    );

    let fallback = block_on(api::dispatch(&host.inner, SERVICE, "render_ui", Value::Null))
        .expect("render sequential fallback")
        .to_string();
    assert!(fallback.contains("left-ok"));
    assert!(fallback.contains("center-ok"));
    assert!(fallback.contains("bar-ok"));
}

#[test]
fn shell_sync_journal_replays_scoped_updates_and_patches_across_pools() {
    use crate::sync::{SyncCursor, SyncJournal, SyncOp};
    use nacho_contracts::ui::{UiPatchEvent, UiPatchOp, UiSlotUpdatedEvent};

    let mut journal = SyncJournal::reset(0);
    let mut cursor = SyncCursor {
        epoch: journal.epoch,
        seq: journal.seq,
    };
    let mut pool_cache = seeded_slot_cache(true);

    journal.record(SyncOp::Patch(UiPatchEvent {
        plugin_id: Some("conversation".to_owned()),
        slot_id: Some("center_stage".to_owned()),
        ops: vec![UiPatchOp::SetMarkdownContent {
            id: "live-tail".to_owned(),
            content: "lo".to_owned(),
            append: true,
        }],
    }));
    journal.apply_to(&mut pool_cache, &mut cursor);
    assert_eq!(
        pool_cache.slot_if_clean("center_stage"),
        Some(vec![UiNode::Markdown {
            id: "live-tail".to_owned(),
            content: "Hello".to_owned(),
            stream_smooth: true,
        }])
    );

    journal.record(SyncOp::Slot(UiSlotUpdatedEvent {
        plugin_id: Some("sidebar".to_owned()),
        surface_id: None,
        slot_id: Some("left_rail".to_owned()),
        session_id: None,
        kind: Some("manual".to_owned()),
    }));
    journal.apply_to(&mut pool_cache, &mut cursor);
    assert!(pool_cache.slot_if_clean("left_rail").is_none());
    assert!(pool_cache.slot_if_clean("center_stage").is_some());
}

#[test]
fn startup_supersedes_workspace_without_changing_navigation() {
    use crate::{cache::SlotCache, extensions, render, sync};
    let host = FakeHost::default();
    for (slot, label) in [("center_stage", "workspace"), ("overlay", "sheet")] {
        call_shell(
            &host,
            "register_slot_surface",
            json!({"id":slot,"plugin_id":"base","slot":slot,
            "root":text_node(label)}),
        );
    }
    call_shell(
        &host,
        "register_slot_provider",
        json!({"id":"boot","plugin_id":"boot","service":"boot","slot":"startup"}),
    );
    let mut provider = UiSurface {
        id: "boot".into(),
        plugin_id: "boot".into(),
        service: "boot".into(),
        priority: 100,
        root: text_node("first screen"),
    };
    let cache = Mutex::new(SlotCache::new());
    let check = |shown: bool| {
        let meta = block_on(extensions::load_slot_meta(&host)).unwrap();
        let version = cache.lock().unwrap().version();
        let cached = block_on(render::window_cached(&host, &meta, &cache, version)).unwrap();
        cache.lock().unwrap().finish_render(version, meta);
        let value = call_shell(&host, "render_ui", Value::Null);
        assert_eq!(value, json!(cached));
        assert_eq!(value.to_string().contains("first screen"), shown);
        assert_eq!(value.to_string().contains("workspace"), !shown);
        assert!(value.to_string().contains("sheet"));
        assert!(host.studio().is_null());
    };
    host.mock_render("boot", &provider);
    check(true);
    let invalidate = |topic, data: &[u8]| {
        let op = sync::classify_event(topic, data).unwrap();
        cache.lock().unwrap().apply_sync_op(&op);
    };
    provider.root = UiNode::Spacer;
    host.mock_render("boot", &provider);
    invalidate(topics::UI_SLOT_UPDATED, br#"{"slot_id":"startup"}"#);
    check(false);
    provider.root = text_node("first screen");
    host.mock_render("boot", &provider);
    invalidate(topics::UI_UPDATED, br#"{"kind":"extensions"}"#);
    check(true);
    host.set_active(BTreeMap::from([("base".into(), json!("Active"))]));
    invalidate(topics::PLUGIN_DEACTIVATED, b"{}");
    check(false);
}

#[test]
fn single_provider_uses_parallel_deadline_and_clears_last_good_on_successful_null() {
    use crate::{cache::SlotCache, extensions, render};
    let host = ParallelCapableHost {
        inner: FakeHost::default(),
        parallel_batches: Mutex::new(Vec::new()),
    };
    call_shell(
        &host.inner,
        "register_slot_provider",
        json!({"id":"one", "plugin_id":"p", "service":"svc", "slot":"single"}),
    );
    let meta = block_on(extensions::load_slot_meta(&host)).unwrap();
    let cache = Mutex::new(SlotCache::new());
    let render = || {
        let version = cache.lock().unwrap().version();
        block_on(render::single_slot(&host, &meta, &cache, version, "single"))
    };
    assert!(render().is_empty());
    host.inner.mock_render(
        "svc",
        &UiSurface {
            id: "one".into(),
            plugin_id: "p".into(),
            service: "svc".into(),
            priority: 1,
            root: text_node("ready"),
        },
    );
    assert_eq!(render(), vec![text_node("ready")]);
    host.inner.renders.lock().unwrap().clear();
    cache.lock().unwrap().mark_all_slots_dirty();
    assert_eq!(render(), vec![text_node("ready")]);
    host.inner.renders.lock().unwrap().insert("svc".into(), Value::Null);
    assert!(render().is_empty());
    host.inner.renders.lock().unwrap().clear();
    assert!(render().is_empty());
    assert_eq!(*host.parallel_batches.lock().unwrap(), [1, 1, 1, 1, 1]);
}

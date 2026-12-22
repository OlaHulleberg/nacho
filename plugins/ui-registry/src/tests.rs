use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Mutex;

use nacho_contracts::services;
use nacho_contracts::storage::{KvDeleteReq, KvEntry, KvListReq, KvListRes, KvPutReq};
use nacho_contracts::topics;
use nacho_contracts::ui::{
    LayoutPatch, RegisterUiProviderReq, SetLayoutPatchReq, SetThemePatchReq, ThemePatch, UiNode,
    UiSnapshot, UiSurface, UiTone,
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

fn root_surface(id: &str, plugin_id: &str, priority: i32, root: UiNode) -> UiSurface {
    UiSurface {
        id: id.to_owned(),
        plugin_id: plugin_id.to_owned(),
        service: "service.demo".to_owned(),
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

fn provider(host: &FakeHost, id: &str, service: &str, priority: i32) {
    let request = RegisterUiProviderReq {
        id: id.to_owned(),
        plugin_id: "shell".to_owned(),
        service: service.to_owned(),
        priority,
        scoped_invalidation: false,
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

#[test]
fn snapshot_preserves_resize_and_dictation_actions_from_window_provider() {
    let host = FakeHost::default();
    provider(&host, "window", "test.shell", 1);
    let mut window = encode(&surface("window", "shell", 1));
    window["root"] = json!({
        "type":"box",
        "style":{"width":252,"key":"pane","resize_width":{
            "min_px":200,"max_px":480,"min_remaining_px":400,"default_px":252,
            "on_resize":{"service":"test.shell","action_id":"resize"}
        }},
        "children":[{
            "type":"composer","field_id":"prompt","action_id":"send",
            "dictation":{"transcribe":{"service":"test.voice","action_id":"transcribe"}}
        }]
    });
    host.renders
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .insert("test.shell".into(), window);
    let root = &call(&host, "get_snapshot", json!({"include_surfaces":false}))["root"];
    assert_eq!(
        root["style"]["resize_width"]["on_resize"]["action_id"],
        "resize"
    );
    assert_eq!(
        root["children"][0]["dictation"]["transcribe"]["action_id"],
        "transcribe"
    );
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
            use_system_titlebar: Some(false),
        },
    );
    layout(
        &host,
        "high",
        10,
        LayoutPatch {
            use_system_titlebar: Some(true),
        },
    );
    let snapshot = snapshot(&host);
    assert_eq!(snapshot.layout.use_system_titlebar, Some(true));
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
            use_system_titlebar: Some(true),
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
    assert_eq!(snapshot.layout.use_system_titlebar, None);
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
fn highest_priority_root_provider_replaces_lower_priority_root() {
    let host = FakeHost::default();
    active(&host, "shell");
    provider(&host, "low", "service.low", 10);
    provider(&host, "high", "service.high", 100);
    render(&host, "service.low", &root_surface("low", "shell", 10, text("low")));
    render(&host, "service.high", &root_surface("high", "shell", 100, text("high")));
    let fast: UiSnapshot =
        serde_json::from_value(call(&host, "get_snapshot", json!({ "include_surfaces": false })))
            .unwrap();
    assert_eq!(fast.root, Some(text("high")));
    assert_eq!(host.rendered_services(), vec!["service.high".to_owned()]);
}

#[test]
fn failing_provider_falls_back_to_next_active_root() {
    let host = FakeHost::default();
    active(&host, "shell");
    provider(&host, "broken", "service.broken", 100);
    provider(&host, "fallback", "service.fallback", 10);
    render(
        &host,
        "service.fallback",
        &root_surface("fallback", "shell", 10, text("ok")),
    );
    let snap = snapshot(&host);
    assert_eq!(snap.root, Some(text("ok")));
    assert_eq!(snap.surfaces.len(), 1);
}

#[test]
fn unregister_removes_provider_and_rendered_surface() {
    let host = FakeHost::default();
    active(&host, "shell");
    provider(&host, "root", "service.root", 0);
    let root = root_surface("root", "shell", 0, text("root"));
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
    provider(&host, "root", "service.root", 0);
    let root = root_surface("root", "shell", 0, text("root"));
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

#[cfg(feature = "native")]
fn seeded_registry_cache() -> crate::cache::RegistryCache {
    use crate::cache::{CompletedBuild, RegistryCache};
    use crate::snapshot::RegistryMeta;

    let mut cache = RegistryCache::new();
    let provider = RegisterUiProviderReq {
        id: "shell-root".to_owned(),
        plugin_id: "nacho.ui.shell".to_owned(),
        service: "service.ui.shell".to_owned(),
        priority: 100,
        scoped_invalidation: true,
    };
    let meta = RegistryMeta {
        surfaces: Vec::new(),
        providers: vec![provider],
        theme: ThemePatch::default(),
        layout: LayoutPatch::default(),
        keybindings: Vec::new(),
    };
    let root = UiNode::Markdown {
        id: "live-md".to_owned(),
        content: "Hello".to_owned(),
        stream_smooth: true,
    };
    let surface = root_surface("shell-root", "nacho.ui.shell", 100, root.clone());
    let snap = UiSnapshot {
        version: 1,
        root: Some(root),
        surfaces: Vec::new(),
        theme: ThemePatch::default(),
        layout: LayoutPatch::default(),
        keybindings: Vec::new(),
    };
    cache.finish_build(CompletedBuild {
        version: 1,
        meta,
        rendered_providers: BTreeMap::from([("shell-root".to_owned(), surface)]),
        snapshot: snap,
        include_surfaces: false,
    });
    cache
}

#[test]
fn registry_cache_patches_live_tail_and_serves_coalesced_updates() {
    use nacho_contracts::ui::{UiPatch, UiPatchEvent, UiPatchOp, UiUpdateRes};

    let mut cache = seeded_registry_cache();
    assert_eq!(
        cache.try_get_update(Some(1), false),
        Some(UiUpdateRes::Unchanged { version: 1 })
    );
    cache.on_stream_event();
    assert_eq!(
        cache.try_get_update(Some(1), false),
        Some(UiUpdateRes::Unchanged { version: 1 })
    );

    for chunk in [" ", "world"] {
        cache.on_patch_event(UiPatchEvent {
            plugin_id: Some("nacho.ui.conversation".to_owned()),
            slot_id: Some("center_stage".to_owned()),
            ops: vec![UiPatchOp::SetMarkdownContent {
                id: "live-md".to_owned(),
                content: chunk.to_owned(),
                append: true,
            }],
        });
    }

    assert_eq!(
        cache.try_get_update(Some(1), false),
        Some(UiUpdateRes::Patch {
            patch: UiPatch {
                base_version: 1,
                version: 3,
                ops: vec![UiPatchOp::SetMarkdownContent {
                    id: "live-md".to_owned(),
                    content: " world".to_owned(),
                    append: true,
                }],
            }
        })
    );
    assert_eq!(
        cache.try_get_update(Some(3), false),
        Some(UiUpdateRes::Unchanged { version: 3 })
    );

    let full_bytes = cache.try_get_snapshot_bytes(false).expect("cached bytes");
    let full: UiSnapshot = serde_json::from_slice(&full_bytes).expect("decode snapshot");
    assert_eq!(full.version, 3);
    assert_eq!(
        full.root,
        Some(UiNode::Markdown {
            id: "live-md".to_owned(),
            content: "Hello world".to_owned(),
            stream_smooth: true,
        })
    );
}

#[test]
fn registry_cache_scopes_slot_updates_and_falls_back_on_full_invalidation() {
    use nacho_contracts::ui::UiSlotUpdatedEvent;

    let mut cache = seeded_registry_cache();
    cache.on_slot_updated(UiSlotUpdatedEvent {
        plugin_id: Some("nacho.ui.conversation".to_owned()),
        surface_id: None,
        slot_id: Some("center_stage".to_owned()),
        session_id: None,
        kind: Some("stream".to_owned()),
    });
    let plan = cache.plan_build();
    assert!(plan.cached_meta.is_some());
    assert_eq!(plan.render_req.dirty_slots, vec!["center_stage".to_owned()]);
    assert!(
        plan.dirty_providers
            .as_ref()
            .is_some_and(|set| set.contains("shell-root"))
    );

    cache.on_domain_invalidation(true);
    let full_plan = cache.plan_build();
    assert!(full_plan.cached_meta.is_none());
    assert!(full_plan.dirty_providers.is_none());
}

#[test]
fn unknown_nodes_do_not_hide_valid_surfaces() {
    let host = FakeHost::default();
    active(&host, "shell");
    provider(&host, "root", "service.root", 10);
    render(
        &host,
        "service.root",
        &root_surface("root", "shell", 10, text("working")),
    );
    let mut invalid = encode(&root_surface("obsolete", "shell", 100, text("old")));
    invalid["root"] = json!({"type":"unknown_widget"});
    host.store()
        .entry(crate::store::SURFACES.to_owned())
        .or_default()
        .insert("obsolete".to_owned(), invalid);
    assert_eq!(snapshot(&host).root, Some(text("working")));
}

#[test]
fn registry_cache_routes_scoped_ui_updated_and_extends_ttl() {
    assert_eq!(crate::cache::SNAPSHOT_CACHE_TTL_MS, 60_000);

    let mut cache = seeded_registry_cache();
    cache.on_ui_updated(Some(&json!({ "kind": "state", "slot": "left_rail" })));
    let scoped = cache.plan_build();
    assert!(scoped.cached_meta.is_some());
    assert_eq!(scoped.render_req.dirty_slots, vec!["left_rail".to_owned()]);
    assert!(
        scoped
            .dirty_providers
            .as_ref()
            .is_some_and(|set| set.contains("shell-root"))
    );

    let mut domain_cache = seeded_registry_cache();
    domain_cache.on_ui_updated(Some(&json!({ "kind": "plugin_repos" })));
    let domain_plan = domain_cache.plan_build();
    assert!(domain_plan.cached_meta.is_some());
    assert!(domain_plan.dirty_providers.is_none());

    domain_cache.on_ui_updated(Some(&json!({ "kind": "plugins" })));
    assert!(domain_cache.plan_build().cached_meta.is_none());
}

#[test]
fn sync_journal_replays_live_patches_and_slot_invalidations_across_pools() {
    use crate::sync::{SyncCursor, SyncJournal, SyncOp};
    use nacho_contracts::ui::{UiPatchEvent, UiPatchOp, UiSlotUpdatedEvent, UiUpdateRes};

    let mut journal = SyncJournal::reset(0);
    let mut cursor = SyncCursor {
        epoch: journal.epoch,
        seq: journal.seq,
    };
    let mut pool_cache = seeded_registry_cache();

    journal.record(SyncOp::Patch(UiPatchEvent {
        plugin_id: Some("nacho.ui.conversation".to_owned()),
        slot_id: Some("center_stage".to_owned()),
        ops: vec![UiPatchOp::SetMarkdownContent {
            id: "live-md".to_owned(),
            content: " there".to_owned(),
            append: true,
        }],
    }));
    journal.apply_to(&mut pool_cache, &mut cursor);

    assert!(matches!(
        pool_cache.try_get_update(Some(1), false),
        Some(UiUpdateRes::Patch { .. })
    ));

    journal.record(SyncOp::Slot(UiSlotUpdatedEvent {
        plugin_id: None,
        surface_id: None,
        slot_id: Some("status_bar".to_owned()),
        session_id: None,
        kind: Some("manual".to_owned()),
    }));
    journal.apply_to(&mut pool_cache, &mut cursor);
    let plan = pool_cache.plan_build();
    assert!(plan.cached_meta.is_some());
    assert_eq!(plan.render_req.dirty_slots, vec!["status_bar".to_owned()]);
}

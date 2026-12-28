use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui::{
    AppContext as _, Entity, Focusable as _, TestAppContext, VisualTestContext, WindowVisibility,
    px, size,
};
use gpui_component::Root;
use nacho_contracts::ui::{
    UiActionReq, UiActionRes, UiClientContext, UiFormFactor, UiInput, UiSnapshot, UiUpdateRes,
    UiViewport,
};
use serde_json::json;

use super::{DropdownOpenOpts, NachoApp};
use crate::{UiBackend, UiFuture};

#[derive(Default)]
struct TestBackend {
    activity: Option<tokio::sync::watch::Receiver<bool>>,
    keyboard: AtomicBool,
    contexts: Mutex<Vec<UiClientContext>>,
    snapshots: AtomicUsize,
    frames: AtomicUsize,
    since: Mutex<Option<u64>>,
    seed: Option<UiSnapshot>,
    root: Option<serde_json::Value>,
    fail_first: usize,
    updates: AtomicUsize,
    fail_updates: usize,
    stall_updates: AtomicBool,
    stalled_drops: AtomicUsize,
    downloads: Option<Mutex<Vec<String>>>,
    imports: AtomicUsize,
    actions: AtomicUsize,
    accepted: Option<Mutex<Vec<UiActionReq>>>,
}

struct StalledRead<'a>(&'a AtomicUsize);

impl Drop for StalledRead<'_> {
    fn drop(&mut self) {
        self.0.fetch_add(1, SeqCst);
    }
}

impl UiBackend for TestBackend {
    fn supports_downloads(&self) -> bool {
        self.downloads.is_some()
    }

    fn save_download(&self, req: UiActionReq, _: UiClientContext, open: bool) -> UiFuture<'_, crate::SavedFile> {
        downloads::record(self, format!("{}:{open}", req.action_id))
    }

    fn save_image_bytes(&self, name: String, mime: String, bytes: Vec<u8>) -> UiFuture<'_, crate::SavedFile> {
        downloads::record(self, format!("{name}:{mime}:{bytes:?}"))
    }

    fn first_frame_rendered(&self) {
        self.frames.fetch_add(1, SeqCst);
    }
    fn get_ui_snapshot(&self, client: UiClientContext) -> UiFuture<'_, UiSnapshot> {
        self.contexts.lock().unwrap().push(client);
        Box::pin(async {
            if self.snapshots.fetch_add(1, SeqCst) < self.fail_first {
                return Err("temporary failure".into());
            }
            if let Some(root) = &self.root {
                return serde_json::from_value(json!({"version":1,"root":root})).map_err(|e| e.to_string());
            }
            if self.accepted.is_some() {
                return serde_json::from_value(json!({"version":1,"root":hold::root()})).map_err(|e|e.to_string());
            }
            serde_json::from_value(json!({
                "version": 1,
                "root": { "type": "column", "children": [
                    { "type": "text_input", "field_id": "field" },
                    { "type": "text_area", "field_id": "notes", "value": "first\nsecond" },
                    { "type": "dropdown", "id": "menu", "label": "Menu", "search_placeholder": "Find" },
                    { "type": "composer", "field_id": "editor", "action_id": "submit",
                      "supports_attachments": true, "attachment_scope": "scope" }
                ]}
            })).map_err(|e| e.to_string())
        })
    }

    fn get_ui_update(
        &self,
        since: Option<u64>,
        client: UiClientContext,
    ) -> UiFuture<'_, UiUpdateRes> {
        self.contexts.lock().unwrap().push(client);
        Box::pin(async move {
            *self.since.lock().unwrap() = since;
            if self.updates.fetch_add(1, SeqCst) < self.fail_updates {
                return Err("offline".into());
            }
            if self.stall_updates.load(SeqCst) {
                let _read = StalledRead(&self.stalled_drops);
                return std::future::pending().await;
            }
            Ok(UiUpdateRes::Unchanged {
                version: since.unwrap_or_default(),
            })
        })
    }

    fn dispatch_ui_action(
        &self,
        req: UiActionReq,
        client: UiClientContext,
    ) -> UiFuture<'_, UiActionRes> {
        self.contexts.lock().unwrap().push(client);
        Box::pin(async {
            self.actions.fetch_add(1, SeqCst);
            if let Some(log) = &self.accepted {
                log.lock().unwrap().push(req);
                return Ok(UiActionRes {ok:true,message:None,data:json!(null)});
            }
            Err("offline".to_owned())
        })
    }

    fn window_activity(&self) -> Option<tokio::sync::watch::Receiver<bool>> {
        self.activity.clone()
    }

    fn keyboard(&self, visible: bool) {
        self.keyboard.store(visible, SeqCst);
    }

    fn release_import(&self, _: &Path) {
        self.imports.fetch_add(1, SeqCst);
    }
}

fn settle(cx: &mut VisualTestContext, condition: impl Fn(&mut VisualTestContext) -> bool) {
    let start = Instant::now();
    loop {
        cx.run_until_parked();
        if condition(cx) {
            return;
        }
        assert!(start.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn mount(cx: &mut TestAppContext) -> (Entity<NachoApp>, Arc<TestBackend>, &mut VisualTestContext) {
    mount_with(cx, TestBackend::default())
}

fn mount_with(
    cx: &mut TestAppContext,
    backend: TestBackend,
) -> (Entity<NachoApp>, Arc<TestBackend>, &mut VisualTestContext) {
    let (app, backend, cx) = start(cx, backend);
    settle(cx, |cx| cx.update(|_, cx| app.read(cx).ui.version == 1));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    (app, backend, cx)
}

fn start(
    cx: &mut TestAppContext,
    backend: TestBackend,
) -> (Entity<NachoApp>, Arc<TestBackend>, &mut VisualTestContext) {
    cx.background_executor.allow_parking();
    let runtime = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap(),
    );
    let backend = Arc::new(backend);
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_reduce_motion(true);
    });
    let mut app = None;
    let (_, cx) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| match backend.seed.clone() {
            Some(snapshot) => {
                NachoApp::with_backend_and_snapshot(runtime, backend.clone(), snapshot, window, cx)
            }
            None => NachoApp::with_backend(runtime, backend.clone(), window, cx),
        });
        app = Some(view.clone());
        Root::new(view, window, cx)
    });
    let app = app.unwrap();
    (app, backend, cx)
}

mod hover_card;
mod recovery;

#[gpui::test]
fn keyboard_tracks_inputs_composer_and_dropdown(cx: &mut TestAppContext) {
    let (view, backend, cx) = mount(cx);
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let handles = cx.update(|_, cx| {
        let app = view.read(cx);
        let editor = &app.composers[&app.drafts.active["editor"]];
        assert_eq!(app.collect_field_values(&["notes".into()], cx)["notes"], "first\nsecond");
        [
            app.text_inputs["field"].focus_handle(cx),
            app.drafts.text_areas["notes"].1.focus_handle(cx),
            editor.focus_handle(cx),
        ]
    });
    for handle in handles {
        cx.update(|window, cx| window.focus(&handle, cx));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(backend.keyboard.load(SeqCst));
        cx.update(|window, cx| window.focus(&view.read(cx).focus_handle.clone(), cx));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(!backend.keyboard.load(SeqCst));
    }
    cx.update(|window, cx| {
        view.update(cx, |app, cx| {
            let opts = DropdownOpenOpts {
                search: Some("Find".into()),
                ..Default::default()
            };
            app.toggle_dropdown("menu".into(), opts, window, cx);
        });
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(backend.keyboard.load(SeqCst));
    let back = |cx: &mut VisualTestContext| {
        cx.update(|window, cx| view.update(cx, |app, cx| app.navigate_back(false, window, cx)))
    };
    assert!(back(cx));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(!backend.keyboard.load(SeqCst));
    assert!(cx.update(|_, cx| view.read(cx).dropdown.id.is_some()));
    assert!(back(cx));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(cx.update(|_, cx| view.read(cx).dropdown.id.is_none()));
    assert!(!back(cx));
}

#[gpui::test]
fn scoped_editor_imports_only_selected_images_and_releases_picker_paths(cx: &mut TestAppContext) {
    let (view, backend, cx) = mount(cx);
    cx.update(|window, cx| {
        view.update(cx, |app, cx| {
            let key = app.drafts.active["editor"].clone();
            assert!(key.contains("scope"));
            assert!(!app.composer_scopes.contains_key(&key));
            app.prompt_attach_images(key, window, cx);
        });
    });
    assert!(cx.did_prompt_for_paths());
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    cx.simulate_path_prompt_response(|_| {
        Some(vec![
            root.join("../../assets/nacho-logo.png"),
            root.join("Cargo.toml"),
        ])
    });
    cx.run_until_parked();
    assert_eq!(backend.imports.load(SeqCst), 2);
    cx.update(|_, cx| {
        let app = view.read(cx);
        let images = &app.composer_attachments[&app.drafts.active["editor"]];
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].attachment.mime_type, "image/png");
        assert!(!images[0].attachment.data_base64.is_empty());
    });
}

#[gpui::test]
fn polling_pauses_and_resumes_incrementally_without_replaying_actions(cx: &mut TestAppContext) {
    let (view, backend, cx) = mount(cx);
    cx.simulate_visibility_change(WindowVisibility::Hidden);
    cx.run_until_parked();
    cx.background_executor
        .advance_clock(Duration::from_secs(10));
    cx.run_until_parked();
    assert_eq!(backend.updates.load(SeqCst), 0);
    cx.simulate_visibility_change(WindowVisibility::Visible);
    cx.run_until_parked();
    cx.background_executor
        .advance_clock(Duration::from_millis(100));
    settle(cx, |cx| {
        backend.updates.load(SeqCst) == 1
            && backend.snapshots.load(SeqCst) == 1
            && cx.update(|_, cx| view.read(cx).refresh.synced_version.load(SeqCst) == 1)
    });
    cx.update(|_, cx| {
        view.update(cx, |app, cx| {
            app.dispatch_ui_action(
                UiActionReq {
                    service: "service".into(),
                    plugin_id: "plugin".into(),
                    surface_id: "field".into(),
                    action_id: "apply".into(),
                    payload: json!({}),
                },
                cx,
            );
        });
    });
    settle(cx, |cx| {
        cx.update(|_, cx| view.read(cx).pending_actions.is_empty())
    });
    cx.background_executor.advance_clock(Duration::from_secs(5));
    cx.run_until_parked();
    cx.background_executor
        .advance_clock(Duration::from_millis(100));
    settle(cx, |_| backend.updates.load(SeqCst) > 0);
    assert_eq!(backend.actions.load(SeqCst), 1);
}

#[gpui::test]
fn native_activity_resumes_after_picker_without_window_callbacks(cx: &mut TestAppContext) {
    let (active, activity) = tokio::sync::watch::channel(true);
    let backend = TestBackend {
        activity: Some(activity),
        ..Default::default()
    };
    let (view, backend, cx) = mount_with(cx, backend);
    let draft = cx.update(|window, cx| {
        let app = view.read(cx);
        let editor = app.composers[&app.drafts.active["editor"]].clone();
        editor.update(cx, |field, cx| field.set_value("draft", window, cx));
        editor
    });
    for select in [true, false] {
        let previous = backend.updates.load(SeqCst);
        cx.update(|window, cx| {
            view.update(cx, |app, cx| {
                app.prompt_attach_images(app.drafts.active["editor"].clone(), window, cx);
            });
        });
        active.send_replace(false);
        cx.run_until_parked();
        cx.background_executor
            .advance_clock(Duration::from_secs(10));
        cx.run_until_parked();
        assert_eq!(backend.updates.load(SeqCst), previous);
        assert_eq!(backend.snapshots.load(SeqCst), 1);
        cx.simulate_path_prompt_response(|_| {
            select.then(|| {
                vec![Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/nacho-logo.png")]
            })
        });
        cx.run_until_parked();
        active.send_replace(true);
        cx.run_until_parked();
        cx.background_executor
            .advance_clock(Duration::from_millis(100));
        settle(cx, |cx| {
            backend.updates.load(SeqCst) > previous
                && cx.update(|_, cx| view.read(cx).refresh.synced_version.load(SeqCst) == 1)
        });
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let app = view.read(cx);
            let key = &app.drafts.active["editor"];
            assert_eq!(app.composers[key].entity_id(), draft.entity_id());
            assert!(draft.read(cx).value().contains("draft"));
            assert_eq!(app.composer_attachments[key].len(), 1);
        });
    }
    active.send_replace(true);
    cx.run_until_parked();
    cx.background_executor.advance_clock(Duration::from_secs(5));
    cx.run_until_parked();
    cx.background_executor
        .advance_clock(Duration::from_millis(100));
    settle(cx, |_| backend.updates.load(SeqCst) > 0);
    assert_eq!(backend.snapshots.load(SeqCst), 1);
    assert_eq!(*backend.since.lock().unwrap(), Some(1));
    assert_eq!(backend.actions.load(SeqCst), 0);
}

#[gpui::test]
fn viewport_changes_invalidate_only_on_breakpoints_and_never_change_platform(
    cx: &mut TestAppContext,
) {
    let (_view, backend, cx) = mount(cx);
    let initial = backend.contexts.lock().unwrap()[0].viewport;
    assert_ne!(initial, UiViewport::Unknown);
    let (width, next) = if initial == UiViewport::Compact {
        (1024., UiViewport::Wide)
    } else {
        (360., UiViewport::Compact)
    };
    for width in [width, width + 10.] {
        cx.simulate_resize(size(px(width), px(700.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
        cx.background_executor
            .advance_clock(Duration::from_millis(50));
        settle(cx, |_| backend.snapshots.load(SeqCst) >= 2);
    }
    let contexts = backend.contexts.lock().unwrap();
    assert_eq!(contexts.len(), 2);
    assert_eq!(contexts[1].viewport, next);
    for context in contexts.iter() {
        assert_eq!(context.os, std::env::consts::OS);
        assert_eq!(context.form_factor, UiFormFactor::Desktop);
        assert_eq!(context.input, UiInput::Pointer);
    }
}

#[gpui::test]
fn unmount_releases_backend_and_stops_polling(cx: &mut TestAppContext) {
    let (view, backend, cx) = mount(cx);
    let _runtime = cx.update(|_, cx| view.read(cx).runtime.clone());
    backend.stall_updates.store(true, SeqCst);
    cx.background_executor.advance_clock(Duration::from_secs(5));
    cx.run_until_parked();
    cx.background_executor
        .advance_clock(Duration::from_millis(50));
    settle(cx, |_| backend.updates.load(SeqCst) == 1);
    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
    cx.background_executor
        .advance_clock(Duration::from_secs(20));
    cx.run_until_parked();
    settle(cx, |_| Arc::strong_count(&backend) == 1);
    assert_eq!(backend.stalled_drops.load(SeqCst), 1);
    assert_eq!(backend.updates.load(SeqCst), 1);
}

#[gpui::test]
fn a_late_completion_cannot_undo_a_newer_selection(cx: &mut TestAppContext) {
    let (view, _, cx) = mount(cx);
    cx.update(|_, cx| {
        view.update(cx, |app, _| {
            let root = serde_json::from_value(json!({
                "type": "dropdown", "id": "menu", "label": "A", "items": [
                    {"id":"a","label":"A","active":true,"action_id":"set"},
                    {"id":"b","label":"B","action_id":"set"},
                    {"id":"c","label":"C","action_id":"set"}
                ]
            }))
            .unwrap();
            app.ui_root = Some(Arc::new(root));
            let request = |id: &str| UiActionReq {
                surface_id: id.into(),
                service: String::new(),
                plugin_id: String::new(),
                action_id: "set".into(),
                payload: serde_json::Value::Null,
            };
            let first = app.begin_preview(&request("b"));
            let second = app.begin_preview(&request("c"));
            app.previews.finish(first);
            let root = app.ui_root.as_deref().unwrap();
            let projected = app.previews.project(root).unwrap();
            assert!(
                matches!(projected, nacho_contracts::ui::UiNode::Dropdown { label, items, .. }
                if label == "C" && items[2].active && !items[0].active)
            );
            app.previews.finish(second);
            assert!(app.previews.project(root).is_none());
            assert!(
                matches!(root, nacho_contracts::ui::UiNode::Dropdown { label, .. } if label == "A")
            );
        });
    });
}

#[gpui::test]
fn restored_drafts_merge_before_current_text_and_submit_both_media_types(cx: &mut TestAppContext) {
    let (view, _, cx) = mount(cx);
    cx.update(|window, cx| {
        view.update(cx, |app, cx| {
            let key = app.drafts.active["editor"].clone();
            let editor = app.composers[&key].clone();
            editor.update(cx, |field, cx| field.set_value("existing", window, cx));
            for text in ["second", "first"] {
                let draft = json!({
                    "field_id":"editor", "text":text,
                    "images":[{"id":"i","name":"i.png","mime_type":"image/png","size_bytes":4,"data_base64":"YWJjZA=="}],
                    "attachments":[{"id":text,"name":"a.txt","mime_type":"text/plain","size_bytes":4}],
                    "audio":[{"id":"clip","name":"a.wav","mime_type":"audio/wav","size_bytes":4,"data_base64":"YWJjZA=="}]
                });
                app.drafts.queue_restore(serde_json::from_value(draft).unwrap());
                app.restore_composer(&key, &editor, window, cx);
            }
            let text = editor.read(cx).value().to_string();
            assert_eq!(text, "first\n\nsecond\n\nexisting");
            let payload = app.build_composer_submit_payload(&[key], text).unwrap();
            assert_eq!(payload["images"].as_array().unwrap().len(), 1);
            assert_eq!(payload["attachments"][0]["id"], "first");
            assert_eq!(payload["attachments"][1]["id"], "second");
            #[cfg(feature = "desktop")]
            assert_eq!(payload["audio"].as_array().unwrap().len(), 1);
        });
    });
}
mod hold;

mod downloads;

#![cfg(feature = "desktop")]

use gpui::{AppContext as _, Entity, Hsla, TestAppContext, VisualTestContext, px, rgb, size};
use gpui_component::{Root, input::TextareaState};
use nacho_contracts::{services, ui::UiActionReq};
use nacho_gpui::NachoApp;
use nacho_host_local::{boot_full_kernel, client::UiTransport};
use nacho_kernel::Payload;
use serde_json::json;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::runtime::Runtime;

const THREAD: &str = "viewport-thread";
const DRAFT: &str = "Retain this draft across layouts";

async fn plugins() -> UiTransport {
    let (kernel, _rpc) = boot_full_kernel(None).await.unwrap();
    let create = json!({ "id": THREAD, "title": "Viewport" });
    kernel
        .call_service(
            services::SESSION,
            "create_session",
            Payload::json(&create).unwrap(),
        )
        .await
        .unwrap();
    let backend = UiTransport::InProcess {
        kernel: kernel.clone(),
    };
    let select = UiActionReq {
        surface_id: "viewport".into(),
        plugin_id: "nacho.ui.shell".into(),
        service: "service.ui.shell".into(),
        action_id: "select_session".into(),
        payload: json!({ "session_id": THREAD }),
    };
    assert!(backend.dispatch_ui_action(&select).await.unwrap().ok);
    kernel.drain_events().await;
    let snapshot = backend.get_ui_snapshot().await.unwrap();
    assert!(snapshot.root.is_some());
    assert!(snapshot.surfaces.is_empty());
    backend
}

fn settle(view: &Entity<NachoApp>, cx: &mut VisualTestContext, mode: &str) {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        cx.run_until_parked();
        if cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let app = view.read(cx);
            assert!(
                Instant::now() < deadline,
                "UI did not reach {mode}: {:?}",
                app.connection
            );
            app.ui.theme.mode.as_deref() == Some(mode) && app.pending_actions.is_empty()
        }) {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn editor(view: &Entity<NachoApp>, cx: &mut VisualTestContext) -> Entity<TextareaState> {
    cx.update(|_, cx| {
        let app = view.read(cx);
        let key = &app.drafts.active["prompt"];
        assert!(key.contains(THREAD), "selection changed: {key}");
        app.composers[key].clone()
    })
}

fn change_theme(view: &Entity<NachoApp>, cx: &mut VisualTestContext, mode: &str, color: Hsla) {
    let old = cx.update(|_, cx| {
        view.update(cx, |app, cx| {
            let old = app.ui.version;
            let action = UiActionReq {
                surface_id: "theme".into(),
                plugin_id: "nacho.ui.theme-obsidian".into(),
                service: "service.ui.theme".into(),
                action_id: "set_mode".into(),
                payload: json!({ "mode": mode }),
            };
            app.dispatch_ui_action(action, cx);
            old
        })
    });
    settle(view, cx, mode);
    cx.update(|window, cx| {
        let app = view.read(cx);
        assert!(app.ui.version > old);
        assert_eq!(app.palette.canvas, color);
        assert!(
            window
                .painted_quads()
                .iter()
                .any(|q| q.background.as_solid() == Some(color))
        );
    });
}

#[gpui::test]
fn plugin_actions_repaint_both_widths_without_replacing_the_selected_draft(
    cx: &mut TestAppContext,
) {
    cx.background_executor.allow_parking();
    let runtime = Arc::new(Runtime::new().unwrap());
    let backend = Arc::new(runtime.block_on(plugins()));
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_reduce_motion(true);
    });
    let mut view = None;
    let (_, cx) = cx.add_window_view(|window, cx| {
        let app = cx.new(|cx| NachoApp::with_backend(runtime, backend, window, cx));
        view = Some(app.clone());
        Root::new(app, window, cx)
    });
    let view = view.unwrap();
    cx.simulate_resize(size(px(1360.), px(860.)));
    settle(&view, cx, "dark");
    let draft = editor(&view, cx);
    cx.update(|window, cx| draft.update(cx, |field, cx| field.set_value(DRAFT, window, cx)));
    for (width, mode, canvas) in [(360., "light", 0xf9f9f8), (1360., "dark", 0x19191b)] {
        cx.simulate_resize(size(px(width), px(720.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        change_theme(&view, cx, mode, rgb(canvas).into());
        let active = editor(&view, cx);
        assert_eq!(active.entity_id(), draft.entity_id());
        cx.update(|_, cx| assert_eq!(active.read(cx).value().to_string(), DRAFT));
    }
}

use super::*;

pub(super) const THREAD: &str = "viewport-thread";
pub(super) const DRAFT: &str = "Retain this draft across layouts";

pub(super) async fn seed(kernel: nacho_kernel::Kernel) -> UiTransport {
    let cancel = nacho_contracts::timer::CancelOwnerTimersReq {
        owner_plugin_id: "nacho.app-updater".into(),
    };
    kernel
        .call_service(
            services::TIMER,
            "cancel_owner",
            Payload::json(&cancel).unwrap(),
        )
        .await
        .unwrap();
    let create = json!({ "id": THREAD, "title": "Viewport" });
    kernel
        .call_service(
            services::SESSION,
            "create_session",
            Payload::json(&create).unwrap(),
        )
        .await
        .unwrap();
    for i in 0..32 {
        let role = if i % 2 == 0 { "user" } else { "assistant" };
        let event = json!({
            "session_id": THREAD, "kind": format!("{role}_message"),
            "payload": { "role": role, "content": format!("Transcript row {i}") },
        });
        kernel
            .call_service(
                services::SESSION,
                "append_event",
                Payload::json(&event).unwrap(),
            )
            .await
            .unwrap();
    }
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

pub(super) fn settle(view: &Entity<NachoApp>, cx: &mut VisualTestContext, mode: &str) {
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

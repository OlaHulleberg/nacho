use super::*;
use crate::SavedFile;
use gpui::{Image, ImageFormat};

pub(super) fn record(backend: &TestBackend, message: String) -> UiFuture<'_, SavedFile> {
    Box::pin(async move {
        backend
            .downloads
            .as_ref()
            .unwrap()
            .lock()
            .unwrap()
            .push(message.clone());
        Ok(SavedFile { message })
    })
}

fn request(action: &str) -> UiActionReq {
    UiActionReq {
        service: "service".into(),
        plugin_id: "plugin".into(),
        surface_id: "field".into(),
        action_id: action.into(),
        payload: json!({}),
    }
}

#[gpui::test]
fn injected_downloads(cx: &mut TestAppContext) {
    let (view, backend, cx) = mount_with(
        cx,
        TestBackend {
            downloads: Some(Default::default()),
            ..Default::default()
        },
    );
    for (action, expected) in [
        ("download_file", "download_file:false"),
        ("open_download", "open_download:true"),
        ("image", "a.png:image/png:[1, 2]"),
    ] {
        cx.update(|_, cx| {
            view.update(cx, |app, cx| {
                if action == "image" {
                    let image = Arc::new(Image::from_bytes(ImageFormat::Png, vec![1, 2]));
                    app.save_lightbox_image("a.png".into(), image, cx);
                } else {
                    app.dispatch_ui_action(request(action), cx);
                    assert!(app.pending_actions.contains("field"));
                }
            })
        });
        settle(cx, |cx| {
            cx.update(|_, cx| {
                let app = view.read(cx);
                app.pending_actions.is_empty()
                    && app.pending_since.is_empty()
                    && app
                        .toasts
                        .iter()
                        .any(|t| !t.is_danger && t.message == expected)
            })
        });
    }
    assert_eq!(backend.actions.load(SeqCst), 0);
    assert_eq!(backend.downloads.as_ref().unwrap().lock().unwrap().len(), 3);
}

#[gpui::test]
fn unavailable_and_expired_downloads(cx: &mut TestAppContext) {
    for (downloads, expected) in [
        (None, "File downloads are unavailable on this device."),
        (Some(Mutex::default()), "This file has expired."),
    ] {
        let (view, backend, cx) = mount_with(
            cx,
            TestBackend {
                downloads,
                ..Default::default()
            },
        );
        cx.update(|_, cx| {
            view.update(cx, |app, cx| {
                let mut req = request("download_file");
                req.payload = json!({"expires_at_ms":0});
                app.dispatch_ui_action(req, cx);
                assert!(app.pending_actions.is_empty());
                assert!(
                    app.toasts
                        .iter()
                        .any(|t| t.is_danger && t.message == expected)
                );
            })
        });
        assert_eq!(backend.actions.load(SeqCst), 0);
    }
}

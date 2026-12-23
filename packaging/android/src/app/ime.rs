use super::*;
use std::{ffi::c_void, sync::LazyLock};
use tokio::sync::watch;

static INSET: LazyLock<watch::Sender<f32>> = LazyLock::new(|| watch::channel(0.).0);

#[unsafe(export_name = "Java_app_getnacho_android_NachoActivity_keyboardInset")]
extern "system" fn keyboard_inset(_: *mut c_void, _: *mut c_void, height: f32) {
    INSET.send_if_modified(|value| {
        let changed = *value != height;
        *value = height;
        changed
    });
}

pub(super) fn height() -> f32 {
    *INSET.borrow()
}

pub(super) fn observe(cx: &mut Context<Bootstrap>) -> Task<()> {
    let mut inset = INSET.subscribe();
    cx.spawn(async move |view, cx| {
        while inset.changed().await.is_ok() {
            if view.update(cx, |_, cx| cx.notify()).is_err() {
                break;
            }
        }
    })
}

pub(super) fn insets() -> Edges<Pixels> {
    let Some(win) = gpui_mobile::android::jni::platform().and_then(|p| p.primary_window()) else {
        return Edges {
            bottom: px(height()),
            ..Default::default()
        };
    };
    let safe = win.safe_area_insets_logical();
    Edges {
        top: px(safe.top),
        bottom: px(safe.bottom.max(height())),
        left: px(safe.left),
        right: px(safe.right),
    }
}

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

pub(super) fn observe(cx: &mut Context<Shell>) -> Task<()> {
    let mut inset = INSET.subscribe();
    cx.spawn(async move |view, cx| {
        while inset.changed().await.is_ok() {
            if view.update(cx, |_, cx| cx.notify()).is_err() {
                break;
            }
        }
    })
}

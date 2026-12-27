use super::{controls::*, *};
use crate::{
    qr,
    scan::{Event, Feed, rotate},
};
use gpui_mobile::android::jni as bridge;
use jni::{
    EnvUnowned, JValue, jni_sig, jni_str,
    objects::{JByteArray, JClass},
};
use std::sync::{
    LazyLock,
    atomic::{AtomicI64, Ordering},
};

static FEED: LazyLock<Feed> = LazyLock::new(Feed::default);
static NEXT: AtomicI64 = AtomicI64::new(1);

#[unsafe(export_name = "Java_app_getnacho_android_QrCamera_stopped")]
extern "system" fn stopped(_: EnvUnowned, _: JClass, id: i64, reason: i32) {
    FEED.send(id, Event::Stopped(reason));
}

#[unsafe(export_name = "Java_app_getnacho_android_QrCamera_frame")]
extern "system" fn frame<'local>(
    mut env: EnvUnowned<'local>,
    _: JClass<'local>,
    id: i64,
    square: JByteArray<'local>,
    degrees: i32,
) {
    env.with_env(|env| -> jni::errors::Result<()> {
        if square.len(env)? <= 720 * 720 {
            let data = env.convert_byte_array(&square)?;
            FEED.send(id, Event::Frame(Arc::new(data), degrees));
        }
        Ok(())
    })
    .resolve::<jni::errors::ThrowRuntimeExAndDefault>()
}

fn camera(id: i64, start: bool) -> Result<(), String> {
    bridge::with_env(|env| {
        let activity = bridge::activity(env)?;
        env.call_method(
            &activity,
            jni_str!("scanQr"),
            jni_sig!("(JZ)V"),
            &[JValue::Long(id), JValue::Bool(start)],
        )
        .map(|_| ())
        .map_err(|e| {
            env.exception_clear();
            e.to_string()
        })
    })
}

pub(super) struct Scanner {
    id: i64,
    image: Option<Arc<RenderImage>>,
}

impl Drop for Scanner {
    fn drop(&mut self) {
        FEED.send(self.id, Event::Stopped(0));
        let _ = camera(self.id, false);
    }
}

enum Output {
    Image(Arc<RenderImage>),
    Code(String),
    Stopped(i32),
}

fn process(data: &[u8], angle: i32) -> Output {
    let Some(gray) = rotate(data, angle) else {
        return Output::Stopped(3);
    };
    let rgba = image::DynamicImage::ImageLuma8(gray.clone()).into_rgba8();
    if let Some(code) = qr::decode(gray) {
        return Output::Code(code);
    }
    Output::Image(Arc::new(RenderImage::new([image::Frame::new(rgba)])))
}

impl Scanner {
    fn replace(&mut self, image: Option<Arc<RenderImage>>, window: &mut Window) {
        if let Some(old) = std::mem::replace(&mut self.image, image) {
            let _ = window.drop_image(old);
        }
    }

    pub(super) fn render(&self, window: &Window, cx: &mut Context<Bootstrap>) -> Stateful<Div> {
        let size = window.viewport_size();
        let insets = ime::insets();
        let width = size.width - insets.left - insets.right;
        let height = size.height - insets.top - insets.bottom;
        let wide = width > height && width > px(500.);
        let side = if wide {
            height.min(width - px(216.))
        } else {
            width.min(height - px(156.))
        };
        let preview = div()
            .size((side - px(32.)).clamp(px(144.), px(430.)))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .bg(rgb(CARD))
            .rounded_xl()
            .overflow_hidden()
            .border_2()
            .border_color(rgb(ACCENT));
        let preview = match &self.image {
            Some(frame) => preview.child(img(frame.clone()).size_full()),
            None => preview.child(note("Opening camera…")),
        };
        pane("scan")
            .items_center()
            .justify_center()
            .gap_4()
            .when(wide, |pane| pane.flex_row())
            .child(preview)
            .child(
                col()
                    .max_w(px(360.))
                    .flex_none()
                    .when(wide, |c| c.w(px(180.)))
                    .child(heading("Scan QR code").flex_none())
                    .child(note("Fit the whole QR code inside the frame."))
                    .child(button("Cancel", false, cx, Bootstrap::back)),
            )
    }
}

impl Bootstrap {
    pub(super) fn reset_pairing(&mut self, window: &mut Window) {
        if let Launch::Unpaired(Pairing::Scan(scanner)) = &mut self.launch {
            scanner.replace(None, window);
        }
        self.launch = Launch::Unpaired(Pairing::Welcome);
    }

    pub(super) fn scan(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pairing_busy.is_some()
            || !matches!(
                self.launch,
                Launch::Revoked | Launch::Unpaired(Pairing::Welcome)
            )
        {
            return;
        }
        self.pairing_error = None;
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let mut receiver = FEED.start(id);
        self.launch = Launch::Unpaired(Pairing::Scan(Scanner { id, image: None }));
        if camera(id, true).is_err() {
            FEED.send(id, Event::Stopped(3));
        }
        cx.spawn_in(window, async move |view, cx| {
            while receiver.changed().await.is_ok() {
                let event = receiver.borrow_and_update().clone();
                let output = match event {
                    Event::Waiting => continue,
                    Event::Stopped(reason) => Output::Stopped(reason),
                    Event::Frame(data, angle) => {
                        let output = cx.background_executor().spawn(async move { process(&data, angle) }).await;
                        if !matches!(*receiver.borrow(), Event::Frame(_, current) if current == angle) {
                            continue;
                        }
                        output
                    }
                };
                if view.update_in(cx, |this, window, cx| {
                    if let Launch::Unpaired(Pairing::Scan(scanner)) = &mut this.launch
                        && scanner.id == id
                    {
                        match output {
                            Output::Image(frame) => scanner.replace(Some(frame), window),
                            other => this.finish_scan(other, window),
                        }
                        cx.notify();
                    }
                }).is_err() {
                    break;
                }
            }
        }).detach();
    }

    fn finish_scan(&mut self, output: Output, window: &mut Window) {
        self.reset_pairing(window);
        self.pairing_error = match output {
            Output::Code(code) => return self.preview(code),
            Output::Stopped(1) => {
                Some("Allow camera access in Android settings or choose Other ways to pair.".into())
            }
            Output::Stopped(2) => Some("No rear camera found. Choose Other ways to pair.".into()),
            Output::Stopped(0) => None,
            _ => Some("Camera unavailable. Try again or choose Other ways to pair.".into()),
        };
    }
}

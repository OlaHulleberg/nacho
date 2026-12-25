use super::*;
use crate::app::{Session, desktop::Desktop};
use crate::transport::LaunchMode;
use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext, point, size};
use gpui_component::Root;
use nacho_kernel::{BoxFuture, Caller, KernelError, Manifest, PluginInstance};
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

#[derive(Default)]
struct Source(AtomicUsize);

fn sample() -> Value {
    let mut bytes = Cursor::new(Vec::new());
    image::RgbaImage::new(48, 48)
        .write_to(&mut bytes, image::ImageFormat::Png)
        .unwrap();
    json!({"mime_type":"image/png","data_base64":STANDARD.encode(bytes.into_inner()),
        "expires_at_ms":now_ms()+90_000})
}

impl PluginInstance for Source {
    fn describe(&self) -> Manifest {
        Manifest {
            id: "fixture".into(),
            version: "1".into(),
            provides: vec!["sample".into()],
            requires: vec![],
        }
    }

    fn mount<'a>(
        &'a self,
        ctx: nacho_kernel::Context,
        _: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            ctx.provide_service("sample")?;
            Ok(())
        })
    }

    fn invoke_service_with_caller<'a>(
        &'a self,
        caller: &'a Caller,
        _: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move {
            assert!(caller.is_host());
            assert_eq!(method, "ui_action");
            assert_eq!(input.content_type, LOCAL_UI);
            let data: Value = input.parse_json()?;
            assert_eq!(data["client_context"]["form_factor"], "desktop");
            assert_eq!(data["payload"], json!({"scope":"a"}));
            self.0.fetch_add(1, SeqCst);
            Payload::json(&json!({"ok":true,"data":{"ephemeral_image":sample()}}))
        })
    }
}

fn root(scope: &str) -> Arc<UiNode> {
    Arc::new(serde_json::from_value(json!({
        "type":"column","gap":0,"children":[{
            "type":"action_button","id":"example","service":"sample","plugin_id":"fixture",
            "action_id":"show","payload":{"ephemeral_image":{"alt":"Private"},"scope":scope},"label":"Show"
        }]
    })).unwrap())
}

fn mount(cx: &mut TestAppContext) -> (Entity<NachoApp>, Arc<Source>, &mut VisualTestContext) {
    cx.background_executor.allow_parking();
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_reduce_motion(true);
    });
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    let kernel = Kernel::new();
    let source = Arc::new(Source::default());
    runtime
        .block_on(kernel.register_plugin(source.clone(), Payload::empty()))
        .unwrap();
    let mut desktop = Desktop::new(LaunchMode::InProcess {
        db_path: None,
        safe_mode: true,
    });
    desktop.transport = Some(Arc::new(UiTransport::InProcess { kernel }));
    let mut handle = None;
    let (_, cx) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| {
            let mut app = NachoApp::mount(runtime, Session::Desktop(desktop), window, cx);
            app.ui_root = Some(root("a"));
            app
        });
        handle = Some(view.clone());
        Root::new(view, window, cx)
    });
    cx.simulate_resize(size(px(400.), px(600.)));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    (handle.unwrap(), source, cx)
}

fn reveal(view: &Entity<NachoApp>, cx: &mut VisualTestContext) {
    cx.simulate_click(point(px(20.), px(15.)), Default::default());
    let start = Instant::now();
    loop {
        cx.run_until_parked();
        let visible = cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let app = view.read(cx);
            assert_eq!(app.ui_root, Some(root("a")));
            assert!(app.image_cache.is_empty());
            app.ephemeral
                .active
                .as_ref()
                .is_some_and(|active| active.picture.is_some())
        });
        if visible {
            return;
        }
        assert!(start.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(3));
    }
}

#[gpui::test]
fn explicit_click_only_and_discard_on_dismiss_change_or_expiry(cx: &mut TestAppContext) {
    let (view, source, cx) = mount(cx);
    assert_eq!(source.0.load(SeqCst), 0);
    reveal(&view, cx);
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        assert_eq!(source.0.load(SeqCst), 1);
        view.update(cx, |app, cx| assert!(app.navigate_back(false, window, cx)));
        window.draw(cx).clear(cx);
        assert!(view.read(cx).ephemeral.active.is_none());
    });
    reveal(&view, cx);
    cx.update(|_, cx| {
        view.update(cx, |app, cx| {
            let active = app.ephemeral.active.as_mut().unwrap();
            active.picture.as_mut().unwrap().expires = now_ms();
            assert!(app.tick_image(app.ephemeral.generation, cx).is_none());
            assert!(app.ephemeral.active.is_none());
        })
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    reveal(&view, cx);
    cx.update(|window, cx| {
        view.update(cx, |app, cx| {
            app.ui_root = Some(root("b"));
            cx.notify();
        });
        window.draw(cx).clear(cx);
        assert!(view.read(cx).ephemeral.active.is_none());
    });
    assert_eq!(source.0.load(SeqCst), 3);
}

#[test]
fn reject_malformed_or_expired_images() {
    for (key, value) in [
        ("mime_type", json!("image/svg+xml")),
        ("data_base64", json!("bm90IHBuZw==")),
        ("expires_at_ms", json!(now_ms())),
        ("expires_at_ms", json!(u64::MAX)),
    ] {
        let mut image = sample();
        image[key] = value;
        assert!(Picture::decode(&image).is_none());
    }
}

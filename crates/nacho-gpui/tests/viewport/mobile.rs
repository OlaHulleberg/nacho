use super::*;
use gpui::{
    Context, Edges, Focusable as _, IntoElement, ParentElement as _, Render, Styled as _, Window,
    div,
};
use nacho_contracts::ui::{
    UiActionRes, UiClientContext, UiFormFactor, UiInput, UiSnapshot, UiUpdateRes, UiViewport,
};
use nacho_gpui::{UiBackend, UiFuture};

struct Mobile(UiTransport);

impl UiBackend for Mobile {
    fn client_context(&self, viewport: UiViewport) -> UiClientContext {
        UiClientContext {
            os: "android".into(),
            form_factor: UiFormFactor::Mobile,
            input: UiInput::Touch,
            viewport,
        }
    }

    fn get_ui_snapshot(&self, client: UiClientContext) -> UiFuture<'_, UiSnapshot> {
        UiBackend::get_ui_snapshot(&self.0, client)
    }

    fn get_ui_update(
        &self,
        since: Option<u64>,
        client: UiClientContext,
    ) -> UiFuture<'_, UiUpdateRes> {
        UiBackend::get_ui_update(&self.0, since, client)
    }

    fn dispatch_ui_action(
        &self,
        req: UiActionReq,
        client: UiClientContext,
    ) -> UiFuture<'_, UiActionRes> {
        UiBackend::dispatch_ui_action(&self.0, req, client)
    }
}

struct Phone {
    app: Entity<NachoApp>,
    bottom: f32,
}

impl Render for Phone {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let insets = Edges {
            top: px(32.),
            bottom: px(self.bottom),
            ..Default::default()
        };
        self.app
            .update(cx, |app, cx| app.set_viewport_insets(insets, cx));
        div()
            .size_full()
            .pt(insets.top)
            .pb(insets.bottom)
            .child(self.app.clone())
    }
}

fn mount(cx: &mut TestAppContext) -> (Entity<Phone>, &mut VisualTestContext) {
    cx.background_executor.allow_parking();
    let runtime = Arc::new(Runtime::new().unwrap());
    let backend = Arc::new(Mobile(runtime.block_on(async {
        let backend = plugins().await;
        let action = UiActionReq {
            surface_id: "conv-new-thread".into(),
            plugin_id: "nacho.ui.sidebar".into(),
            service: "service.ui.sidebar".into(),
            action_id: "new_thread".into(),
            payload: json!({}),
        };
        assert!(backend.dispatch_ui_action(&action).await.unwrap().ok);
        if let UiTransport::InProcess { kernel } = &backend {
            kernel.drain_events().await;
        }
        backend
    })));
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_reduce_motion(true);
    });
    let mut view = None;
    let (_, cx) = cx.add_window_view(|window, cx| {
        let app = cx.new(|cx| NachoApp::with_backend(runtime, backend, window, cx));
        let phone = cx.new(|_| Phone { app, bottom: 24. });
        view = Some(phone.clone());
        Root::new(phone, window, cx)
    });
    cx.simulate_resize(size(px(412.), px(915.)));
    cx.run_until_parked();
    cx.background_executor
        .advance_clock(Duration::from_millis(50));
    let phone = view.unwrap();
    let app = cx.update(|_, cx| phone.read(cx).app.clone());
    settle(&app, cx, "dark");
    (phone, cx)
}

fn measure(
    phone: &Entity<Phone>,
    cx: &mut VisualTestContext,
    (width, height, bottom): (f32, f32, f32),
) -> Entity<TextareaState> {
    cx.simulate_resize(size(px(width), px(height)));
    cx.update(|window, cx| {
        phone.update(cx, |phone, cx| {
            phone.bottom = bottom;
            cx.notify();
        });
        window.draw(cx).clear(cx);
        let app = phone.read(cx).app.read(cx);
        let key = &app.drafts.active["prompt"];
        assert!(key.contains("composer-draft"), "unexpected selection: {key}");
        let scale = window.scale_factor();
        let quads = window.painted_quads();
        let card = quads
            .iter()
            .find(|q| {
                q.background.as_solid() == Some(app.palette.card)
                    && q.bounds.size.width.as_f32() > width * 0.7 * scale
            })
            .unwrap()
            .bounds;
        let top = card.top().as_f32() / scale;
        let end = card.bottom().as_f32() / scale;
        let usable = height - 32. - bottom;
        assert!(top >= 32. + 42. && end <= height - bottom);
        if usable >= 600. {
            let art = quads
                .iter()
                .find(|q| {
                    q.background.as_solid().is_none()
                        && q.bounds.size.width.as_f32() >= width * 0.9 * scale
                })
                .unwrap()
                .bounds;
            let gap = top - art.bottom().as_f32() / scale;
            assert!((0. ..=16.).contains(&gap), "gap {gap}");
            let center = ((art.top().as_f32() / scale + end) / 2. - 32.) / usable;
            assert!((0.45..=0.55).contains(&center), "center {center}");
        }
        app.composers[key].clone()
    })
}

#[gpui::test]
fn empty_mobile_thread_centers_prompt_and_keeps_draft_above_ime(cx: &mut TestAppContext) {
    let (phone, cx) = mount(cx);
    let draft = measure(&phone, cx, (412., 915., 24.));
    cx.update(|window, cx| {
        draft.update(cx, |field, cx| {
            field.set_value(DRAFT, window, cx);
            field.focus(window, cx);
        })
    });
    for screen in [
        (412., 915., 382.),
        (390., 844., 24.),
        (320., 568., 24.),
        (360., 720., 24.),
        (915., 412., 24.),
        (915., 412., 146.),
        (412., 915., 24.),
    ] {
        let editor = measure(&phone, cx, screen);
        assert_eq!(editor.entity_id(), draft.entity_id());
        cx.update(|window, cx| {
            assert_eq!(editor.read(cx).value().as_ref(), DRAFT);
            assert!(editor.focus_handle(cx).is_focused(window));
        });
    }
}

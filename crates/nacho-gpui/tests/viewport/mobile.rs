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

async fn drain(transport: &UiTransport) {
    match transport {
        UiTransport::InProcess { kernel } => kernel.drain_events().await,
        #[cfg(feature = "desktop")]
        UiTransport::Remote { .. } => unreachable!(),
    }
}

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
        Box::pin(async move {
            let result = UiBackend::dispatch_ui_action(&self.0, req, client).await?;
            drain(&self.0).await;
            Ok(result)
        })
    }
}

struct Phone {
    app: Entity<NachoApp>,
    bottom: f32,
    session_action: std::rc::Rc<std::cell::Cell<bool>>,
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
        drain(&backend).await;
        backend
    })));
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_reduce_motion(true);
    });
    let mut view = None;
    let (_, cx) = cx.add_window_view(|window, cx| {
        let session_action = std::rc::Rc::new(std::cell::Cell::new(false));
        let clicked = session_action.clone();
        let reset = session_action.clone();
        let app = cx.new(|cx| {
            NachoApp::with_backend(runtime, backend, window, cx)
                .with_session_action("Reset action", "refresh-cw", move |_, _, _| reset.set(false))
                .with_session_action("Local action", "log-out", move |_, _, _| clicked.set(true))
        });
        let phone = cx.new(|_| Phone {
            app,
            bottom: 24.,
            session_action,
        });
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

fn navigate(
    app: &Entity<NachoApp>,
    cx: &mut VisualTestContext,
    action_id: &str,
    payload: serde_json::Value,
) {
    let req = UiActionReq {
        surface_id: "navigation".into(),
        plugin_id: "nacho.ui.shell".into(),
        service: if action_id == "open" {
            "client.pane"
        } else {
            "service.ui.shell"
        }
        .into(),
        action_id: action_id.into(),
        payload,
    };
    cx.update(|_, cx| app.update(cx, |app, cx| app.dispatch_ui_action(req, cx)));
    settle(app, cx, "dark");
}

#[gpui::test]
fn drawer_footer_runs_only_the_local_session_action(cx: &mut TestAppContext) {
    let (phone, cx) = mount(cx);
    let app = cx.update(|_, cx| phone.read(cx).app.clone());
    navigate(&app, cx, "open", json!({"key":"shell-rail"}));
    assert!(!cx.update(|_, cx| phone.read(cx).session_action.get()));
    cx.simulate_click(gpui::point(px(90.), px(867.)), Default::default());
    assert!(cx.update(|_, cx| phone.read(cx).session_action.get()));
    cx.simulate_click(gpui::point(px(90.), px(819.)), Default::default());
    assert!(!cx.update(|_, cx| phone.read(cx).session_action.get()));
    assert!(cx.update(|_, cx| app.read(cx).pending_actions.is_empty()));
}

fn retrace_seeded_thread(
    app: &Entity<NachoApp>,
    cx: &mut VisualTestContext,
    back: impl Fn(&mut VisualTestContext) -> bool,
) {
    assert!(back(cx));
    assert!(cx.update(|_, cx| app.read(cx).drafts.active["prompt"].contains(THREAD)));
    assert!(back(cx));
    assert!(!back(cx));
}

#[gpui::test]
fn system_back_retraces_thread_and_settings_navigation_then_propagates(cx: &mut TestAppContext) {
    let (phone, cx) = mount(cx);
    let app = cx.update(|_, cx| phone.read(cx).app.clone());
    let _keys = cx.update(|_, cx| {
        let view = app.clone();
        cx.intercept_keystrokes(move |event, window, cx| {
            if event.keystroke.key == "escape" {
                view.update(cx, |app, cx| app.handle_system_back(false, window, cx));
            }
        })
    });
    let back = |cx: &mut VisualTestContext| {
        let consumed = cx.update(|window, cx| {
            window.dispatch_keystroke(gpui::Keystroke::parse("escape").unwrap(), cx)
        });
        settle(&app, cx, "dark");
        consumed
    };
    let drawer = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            app.read(cx)
                .layers
                .dismissal()
                .is_some_and(|req| req.service == "client.pane")
        })
    };
    retrace_seeded_thread(&app, cx, back);
    navigate(&app, cx, "open", json!({"key":"shell-rail"}));
    assert!(drawer(cx));
    assert!(back(cx));
    assert!(!drawer(cx));
    navigate(&app, cx, "open", json!({"key":"shell-rail"}));
    navigate(&app, cx, "select_session", json!({"session_id": THREAD}));
    assert!(!drawer(cx));
    assert!(back(cx));
    assert!(!drawer(cx));
    assert!(!back(cx));

    navigate(&app, cx, "open", json!({"key":"shell-rail"}));
    navigate(
        &app,
        cx,
        "set_view",
        json!({"view":"settings","tab":"__index"}),
    );
    navigate(
        &app,
        cx,
        "set_view",
        json!({"view":"settings","tab":"appearance"}),
    );
    assert!(!drawer(cx));
    assert!(back(cx));
    assert!(back(cx));
    assert!(!back(cx));
    assert!(cx.update(|_, cx| app.read(cx).drafts.active.contains_key("prompt")));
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

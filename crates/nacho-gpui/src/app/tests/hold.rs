use super::*;
use gpui::{MouseButton, Pixels, Point, TouchEvent, TouchId, TouchPhase, point};

type Pos = Point<Pixels>;

fn setup(
    cx: &mut TestAppContext,
    reduced: bool,
) -> (
    Entity<NachoApp>,
    Arc<TestBackend>,
    Pos,
    &mut VisualTestContext,
) {
    let (app, backend, cx) = mount_with(
        cx,
        TestBackend {
            accepted: Some(Default::default()),
            ..Default::default()
        },
    );
    cx.simulate_resize(size(px(412.), px(915.)));
    cx.update(|window, cx| {
        cx.set_reduce_motion(reduced);
        app.update(cx, |app, cx| {
            app.set_viewport_insets(
                gpui::Edges {
                    bottom: px(260.),
                    ..Default::default()
                },
                cx,
            );
            cx.notify();
        });
        window.draw(cx).clear(cx);
        let state = app.read(cx);
        let editor = state.composers[&state.drafts.active["editor"]].clone();
        editor.update(cx, |field, cx| field.set_value("body", window, cx));
    });
    cx.run_until_parked();
    let pos = cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        let accent = app.read(cx).palette.accent;
        let q = window
            .painted_quads()
            .into_iter()
            .find(|q| {
                q.background.as_solid() == Some(accent)
                    && q.bounds.size.width.as_f32() < 60. * window.scale_factor()
            })
            .unwrap();
        point(
            px(q.bounds.center().x.as_f32() / window.scale_factor()),
            px(q.bounds.center().y.as_f32() / window.scale_factor()),
        )
    });
    (app, backend, pos, cx)
}

fn advance(cx: &mut VisualTestContext, ms: u64) {
    cx.background_executor
        .advance_clock(Duration::from_millis(ms));
    cx.run_until_parked();
    cx.update(|w, cx| w.draw(cx).clear(cx));
}

#[gpui::test]
fn latch_tracks_clock_and_dismisses_without_submission(cx: &mut TestAppContext) {
    let (app, backend, pos, cx) = setup(cx, false);
    cx.simulate_mouse_down(pos, MouseButton::Left, Default::default());
    advance(cx, 175);
    cx.update(|_, cx| {
        assert!(app.read(cx).menus.hold.active());
        assert!(app.read(cx).menus.hold.bounds().is_empty());
    });
    advance(cx, 165);
    let width = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| app.read(cx).menus.hold.bounds()[0].size.width)
    };
    let initial = width(cx);
    advance(cx, 135);
    let peak = width(cx);
    advance(cx, 145);
    let end = width(cx);
    assert!(initial < end && peak > end);
    cx.simulate_mouse_up(pos, MouseButton::Left, Default::default());
    cx.update(|_, cx| {
        let state = &app.read(cx).menus.hold;
        assert!(state.active());
        let rect = state.bounds()[1];
        assert!((rect.bottom() - pos.y).abs() < px(46.));
        assert!((rect.right() - pos.x).abs() < px(22.));
    });
    cx.simulate_keystrokes("escape");
    advance(cx, 130);
    cx.update(|_, cx| assert!(!app.read(cx).menus.hold.active()));
    cx.simulate_mouse_down(pos, MouseButton::Right, Default::default());
    cx.update(|w, cx| {
        app.update(cx, |app, cx| {
            assert!(app.menus.hold.active());
            assert!(app.navigate_back(true, w, cx));
        })
    });
    advance(cx, 130);
    cx.update(|_, cx| assert!(!app.read(cx).menus.hold.active()));
    assert_eq!(backend.actions.load(SeqCst), 0);
}

#[gpui::test]
fn touch_drag_commits_once_with_reduced_motion(cx: &mut TestAppContext) {
    let (app, backend, pos, cx) = setup(cx, true);
    let touch = |phase, position| TouchEvent {
        id: TouchId(1),
        phase,
        position,
        force: None,
        predicted_position: None,
    };
    cx.simulate_event(touch(TouchPhase::Started, pos));
    advance(cx, 340);
    let target = cx.update(|_, cx| {
        let bounds = app.read(cx).menus.hold.bounds();
        assert_eq!(bounds[1].size.width, px(246.));
        bounds[1].center()
    });
    cx.simulate_event(touch(TouchPhase::Moved, target));
    cx.simulate_event(touch(TouchPhase::Ended, target));
    settle(cx, |_| {
        !backend
            .accepted
            .as_ref()
            .unwrap()
            .lock()
            .unwrap()
            .is_empty()
    });
    let log = backend.accepted.as_ref().unwrap().lock().unwrap();
    assert_eq!(log.len(), 1);
    assert_eq!(
        log[0].payload,
        json!({"option":2,"fields":{"editor":"body"}})
    );
    cx.update(|w, cx| {
        w.draw(cx).clear(cx);
        let app = app.read(cx);
        assert!(!app.menus.hold.active());
        assert!(
            app.composers[&app.drafts.active["editor"]]
                .read(cx)
                .value()
                .is_empty()
        );
    });
}

pub(super) fn root() -> serde_json::Value {
    json!({
        "type":"column","children":[
            {"type":"box","style":{"height":340}},
            {"type":"composer","field_id":"editor","action_id":"post","bottom_right":[
                {"type":"action_button","variant":"circle_send","id":"submit","action_id":"post",
                "field_ids":["editor"],"hold_menu":[
                {"label":"One","id":"one","action_id":"post","payload":{"option":1}},
                {"label":"Two","id":"two","action_id":"post","payload":{"option":2}}]}
            ]}
        ]
    })
}

#[gpui::test]
fn mouse_slop_and_outside_release_preserve_the_draft(cx: &mut TestAppContext) {
    let (app, backend, pos, cx) = setup(cx, true);
    for delay in [100, 350] {
        cx.simulate_mouse_down(pos, MouseButton::Left, Default::default());
        advance(cx, delay);
        let outside = point(px(20.), px(35.));
        cx.simulate_mouse_move(outside, MouseButton::Left, Default::default());
        cx.simulate_mouse_up(outside, MouseButton::Left, Default::default());
        advance(cx, 360);
        cx.update(|_, cx| {
            let app = app.read(cx);
            assert!(!app.menus.hold.active());
            assert_eq!(
                app.composers[&app.drafts.active["editor"]].read(cx).value(),
                "body"
            );
        });
    }
    assert_eq!(backend.actions.load(SeqCst), 0);
}

#[gpui::test]
fn latched_item_uses_the_same_submission_path(cx: &mut TestAppContext) {
    let (app, backend, pos, cx) = setup(cx, true);
    cx.simulate_mouse_down(pos, MouseButton::Left, Default::default());
    advance(cx, 340);
    cx.simulate_mouse_up(pos, MouseButton::Left, Default::default());
    let item = cx.update(|_, cx| app.read(cx).menus.hold.bounds()[0].center());
    cx.simulate_click(item, Default::default());
    settle(cx, |_| {
        !backend
            .accepted
            .as_ref()
            .unwrap()
            .lock()
            .unwrap()
            .is_empty()
    });
    let log = backend.accepted.as_ref().unwrap().lock().unwrap();
    assert_eq!(log.len(), 1);
    assert_eq!(
        log[0].payload,
        json!({"option":1,"fields":{"editor":"body"}})
    );
}

#[gpui::test]
fn pointer_drag_chooses_the_hovered_row(cx: &mut TestAppContext) {
    let (app, backend, pos, cx) = setup(cx, false);
    cx.simulate_mouse_down(pos, MouseButton::Left, Default::default());
    advance(cx, 340);
    advance(cx, 275);
    let item = cx.update(|_, cx| app.read(cx).menus.hold.bounds()[1].center());
    cx.simulate_mouse_move(item, MouseButton::Left, Default::default());
    cx.simulate_mouse_up(item, MouseButton::Left, Default::default());
    settle(cx, |_| {
        !backend
            .accepted
            .as_ref()
            .unwrap()
            .lock()
            .unwrap()
            .is_empty()
    });
    let log = backend.accepted.as_ref().unwrap().lock().unwrap();
    assert_eq!(log.len(), 1);
    assert_eq!(
        log[0].payload,
        json!({"option":2,"fields":{"editor":"body"}})
    );
}

use super::*;
use crate::render_hover_card::{HoverCardView, status_label};
use gpui::{Bounds, Modifiers, Pixels, Point, point};
use nacho_contracts::ui::HoverCardStatus;

fn hover(cx: &mut VisualTestContext, position: Point<Pixels>) {
    cx.simulate_mouse_move(position, None, Modifiers::default());
    cx.background_executor
        .advance_clock(Duration::from_millis(600));
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
}

fn popup(cx: &mut VisualTestContext) -> Option<Bounds<Pixels>> {
    let card = cx.debug_bounds("hover-card")?;
    cx.update(|window, _| {
        let scale = window.scale_factor();
        window
            .painted_quads()
            .iter()
            .map(|quad| quad.bounds.map(|value| px(value.as_f32() / scale)))
            .filter(|quad| {
                quad.left() < card.left()
                    && quad.right() > card.right()
                    && quad.top() < card.top()
                    && quad.bottom() > card.bottom()
            })
            .min_by(|a, b| a.size.width.as_f32().total_cmp(&b.size.width.as_f32()))
    })
}

fn row(id: &str, height: u16, title: &str, children: serde_json::Value) -> serde_json::Value {
    json!({
        "type":"clickable", "id":id, "action_id":"open",
        "style":{
            "height":height, "axis":"horizontal", "align":"center", "justify":"end",
            "hover_card":{
                "title":title,
                "status":{"label":"Running","tone":"accent","started_at_ms":1},
                "rows":[{"label":"Branch","value":"x".repeat(400),"mono":true}],
                "sections":[
                    {"label":"Task","text":"word ".repeat(400)},
                    {"label":"Result","text":"y".repeat(2000)}
                ],
                "footer":"z".repeat(200)
            }
        },
        "children":children
    })
}

fn sidebar() -> serde_json::Value {
    let cancel = json!([{
        "type":"action_button", "id":"cancel", "action_id":"cancel", "icon":"x",
        "variant":"compact_icon", "tooltip":"Cancel subagent"
    }]);
    json!({
        "type":"box", "style":{"axis":"horizontal","justify":"end","full_height":true}, "children":[
            {"type":"box","style":{"width":240},"children":[
                {"type":"box","style":{"height":100}},
                row("short", 100, "Short", cancel),
                row("tall", 900, &"t".repeat(600), json!([]))
            ]}
        ]
    })
}

#[gpui::test]
fn hover_card_stays_in_the_window_and_yields_to_the_cancel_button(cx: &mut TestAppContext) {
    let backend = TestBackend {
        root: Some(sidebar()),
        accepted: Some(Default::default()),
        ..Default::default()
    };
    let (_, backend, cx) = mount_with(cx, backend);
    for (width, height) in [(1000., 700.), (320., 600.), (1000., 320.)] {
        cx.simulate_resize(size(px(width), px(height)));
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        for y in [220., height - 4.] {
            hover(cx, point(px(4.), px(4.)));
            assert!(popup(cx).is_none());
            hover(cx, point(px(width - 20.), px(y)));
            let card = popup(cx).unwrap();
            assert!(card.left() >= px(0.) && card.right() <= px(width), "{card:?}");
            assert!(card.top() >= px(0.) && card.bottom() <= px(height), "{card:?}");
            assert!(card.size.width <= px(320.), "{card:?}");
        }
    }
    let button = point(px(988.), px(150.));
    hover(cx, point(px(800.), px(150.)));
    assert!(popup(cx).is_some());
    hover(cx, button);
    assert!(cx.debug_bounds("hover-card").is_none());
    cx.simulate_click(button, Modifiers::default());
    settle(cx, |_| backend.actions.load(SeqCst) == 1);
    let accepted = backend.accepted.as_ref().unwrap().lock().unwrap();
    assert_eq!(accepted[0].action_id, "cancel");
}

fn tick(cx: &mut VisualTestContext, seconds: usize) {
    for _ in 0..seconds {
        cx.background_executor.advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
    }
}

#[gpui::test]
fn running_cards_tick_only_while_visible(cx: &mut TestAppContext) {
    let backend = TestBackend {
        root: Some(sidebar()),
        ..Default::default()
    };
    let (_, _, cx) = mount_with(cx, backend);
    let ticks = Arc::new(AtomicUsize::new(0));
    let seen = ticks.clone();
    let _cards = cx.update(|_, cx| {
        cx.observe_new::<HoverCardView>(move |_, _, cx| {
            let seen = seen.clone();
            cx.observe_self(move |_, _| {
                seen.fetch_add(1, SeqCst);
            })
            .detach();
        })
    });
    cx.simulate_resize(size(px(1000.), px(700.)));
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let row = point(px(800.), px(150.));
    hover(cx, row);
    assert!(popup(cx).is_some());
    let start = ticks.load(SeqCst);
    tick(cx, 3);
    assert_eq!(ticks.load(SeqCst), start + 3);
    hover(cx, point(px(988.), px(150.)));
    assert!(popup(cx).is_none());
    tick(cx, 1);
    let hidden = ticks.load(SeqCst);
    tick(cx, 5);
    assert_eq!(ticks.load(SeqCst), hidden);
    hover(cx, row);
    assert!(popup(cx).is_some());
    tick(cx, 2);
    assert_eq!(ticks.load(SeqCst), hidden + 2);
}

#[test]
fn running_status_formats_elapsed_time() {
    let status = HoverCardStatus {
        label: "Running".into(),
        started_at_ms: Some(1_000),
        ..Default::default()
    };
    for (now, label) in [
        (0, "Running"),
        (43_000, "Running · 42s"),
        (253_000, "Running · 4m 12s"),
        (4_321_000, "Running · 1h 12m"),
    ] {
        assert_eq!(status_label(&status, now), label);
    }
}

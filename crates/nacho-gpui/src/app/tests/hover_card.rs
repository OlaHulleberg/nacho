use super::*;
use gpui::{Modifiers, point};

#[gpui::test]
fn hover_card_stays_inside_the_window_at_the_right_edge(cx: &mut TestAppContext) {
    let root = json!({
        "type":"box", "style":{"axis":"horizontal","justify":"end","full_height":true}, "children":[
            {"type":"box","style":{"width":240},"children":[
                {"type":"clickable","id":"row","action_id":"open","style":{
                    "height":400,
                    "hover_card":{
                        "title":"A long title that wraps over more than a single line of the card",
                        "status":{"label":"Running","tone":"accent"},
                        "rows":[{"label":"Branch","value":"feature/".repeat(20),"mono":true}],
                        "sections":[{"label":"Task","text":"word ".repeat(400)}],
                        "footer":"id"
                    }
                },"children":[{"type":"text","value":"Row"}]}
            ]}
        ]
    });
    let backend = TestBackend {
        root: Some(root),
        ..Default::default()
    };
    let (_, _, cx) = mount_with(cx, backend);
    for (width, height) in [(1000., 700.), (320., 600.)] {
        cx.simulate_resize(size(px(width), px(height)));
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.simulate_mouse_move(point(px(4.), px(height - 4.)), None, Modifiers::default());
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("hover-card").is_none());
        cx.simulate_mouse_move(point(px(width - 20.), px(200.)), None, Modifiers::default());
        cx.background_executor
            .advance_clock(Duration::from_millis(600));
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let card = cx.debug_bounds("hover-card").unwrap();
        assert!(card.left() >= px(0.) && card.right() <= px(width), "{card:?}");
        assert!(card.top() >= px(0.) && card.bottom() <= px(height), "{card:?}");
        assert!(card.size.width <= px(320.), "{card:?}");
    }
}

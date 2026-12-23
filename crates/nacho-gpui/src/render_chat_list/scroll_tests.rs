use gpui::{
    Context, IntoElement, ListState, PlatformInput, Render, ScrollDelta, ScrollEvent, Styled as _,
    TestAppContext, TouchPhase, VisualTestContext, Window, div, list, point, px,
};
use nacho_contracts::ui::ScrollMode;

use super::{new_list_state, virtual_row};

struct TestList(ListState);

impl Render for TestList {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.0.clone();
        let view = cx.entity_id();
        list(state.clone(), move |_, _, _| {
            let row = div().h(px(40.)).into_any_element();
            virtual_row(row, Default::default(), state.clone(), view)
        })
        .w(px(200.))
        .h(px(200.))
    }
}

fn mount(cx: &mut TestAppContext, mode: ScrollMode) -> (ListState, &mut VisualTestContext) {
    let state = new_list_state(mode).measure_all();
    state.reset(30);
    let (_, cx) = cx.add_window_view(|_, _| TestList(state.clone()));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    (state, cx)
}

fn swipe(cx: &mut VisualTestContext, deltas: &[f32]) {
    cx.update(|window, cx| {
        for (index, dy) in deltas.iter().enumerate() {
            let event = ScrollEvent {
                position: point(px(50.), px(50.)),
                delta: ScrollDelta::Pixels(point(px(0.), px(*dy))),
                touch_phase: if index == 0 {
                    TouchPhase::Started
                } else {
                    TouchPhase::Moved
                },
                ..Default::default()
            };
            window.dispatch_event(PlatformInput::Scroll(event), cx);
        }
        window.draw(cx).clear(cx);
    });
}

#[gpui::test]
fn trackpad_reversal_preserves_fractional_motion_between_frames(cx: &mut TestAppContext) {
    let (state, cx) = mount(cx, ScrollMode::VirtualizedTop);
    swipe(cx, &[-30.5, -2.25, 5.]);
    assert_eq!(state.scroll_px_offset_for_scrollbar().y, px(-27.75));
}

#[gpui::test]
fn trackpad_can_scroll_away_from_tail_and_back(cx: &mut TestAppContext) {
    let (state, cx) = mount(cx, ScrollMode::VirtualizedTail);
    assert!(state.is_following_tail());
    state.scroll_to_end();
    swipe(cx, &[0., 0.5, 15., 5.]);
    assert_eq!(state.scroll_px_offset_for_scrollbar().y, px(-979.5));
    assert!(!state.is_following_tail());
    swipe(cx, &[-30.]);
    assert!(state.is_following_tail());
}

#[gpui::test]
fn trackpad_keeps_the_edge_during_a_burst(cx: &mut TestAppContext) {
    let (state, cx) = mount(cx, ScrollMode::VirtualizedTop);
    swipe(cx, &[-950.]);
    swipe(cx, &[-60., -5.]);
    assert_eq!(state.scroll_px_offset_for_scrollbar().y, px(-1000.));
    swipe(cx, &[990.]);
    swipe(cx, &[15., 2.]);
    assert_eq!(state.scroll_px_offset_for_scrollbar().y, px(0.));
}

#[gpui::test]
fn horizontal_swipes_and_wheel_notches_keep_native_behavior(cx: &mut TestAppContext) {
    let (state, cx) = mount(cx, ScrollMode::VirtualizedTop);
    for delta in [
        ScrollDelta::Pixels(point(px(-60.), px(0.))),
        ScrollDelta::Lines(point(0., -2.)),
    ] {
        cx.simulate_event(ScrollEvent {
            position: point(px(50.), px(50.)),
            delta,
            ..Default::default()
        });
    }
    assert_eq!(state.scroll_px_offset_for_scrollbar().y, px(-40.));
}

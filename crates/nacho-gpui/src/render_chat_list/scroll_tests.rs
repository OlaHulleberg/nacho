use gpui::{
    Context, IntoElement, ListState, PlatformInput, Render, ScrollDelta, ScrollEvent, Styled as _,
    TestAppContext, TouchPhase, VisualTestContext, Window, div, list, point, px,
};
use nacho_contracts::ui::ScrollMode;

use super::{Trackpad, Viewport, new_list_state, virtual_row};

struct TestList(ListState, Trackpad);

impl Render for TestList {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.0.clone();
        let trackpad = self.1.clone();
        trackpad.advance(Viewport::List(&state), window, cx);
        let view = cx.entity_id();
        list(state.clone(), move |_, _, _| {
            let row = div().h(px(40.)).into_any_element();
            virtual_row(
                row,
                Default::default(),
                state.clone(),
                trackpad.clone(),
                view,
            )
        })
        .w(px(200.))
        .h(px(200.))
    }
}

fn mount(cx: &mut TestAppContext, mode: ScrollMode) -> (ListState, &mut VisualTestContext) {
    let state = new_list_state(mode).measure_all();
    state.reset(30);
    let (_, cx) = cx.add_window_view(|_, _| TestList(state.clone(), Trackpad::default()));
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
fn prepend_with_changing_loader_preserves_anchor_without_jumping(cx: &mut TestAppContext) {
    use std::sync::Arc;
    use nacho_contracts::ui::{NodeStyle, UiNode};
    use super::{VirtualListRow, diff_rows};

    let row = |key: &str| {
        Arc::new(VirtualListRow {
            node: UiNode::Box {
                style: NodeStyle {
                    key: Some(key.to_owned()),
                    ..NodeStyle::default()
                },
                children: Vec::new(),
            },
            gap_above: 0,
        })
    };
    let prev = vec![
        row("history-loading-before-200"),
        row("user-turn-200"),
        row("reply-201"),
    ];
    let next = vec![
        row("history-loading-before-100"),
        row("user-turn-100"),
        row("reply-101"),
        row("user-turn-200"),
        row("reply-201"),
    ];
    let diff = diff_rows(&prev, &next).expect("prepend diff");
    assert_eq!(diff.dropped_front, 1);
    assert_eq!(diff.added_front, 3);

    let state = new_list_state(ScrollMode::VirtualizedTail).measure_all();
    state.reset(prev.len());
    let (_, cx) = cx.add_window_view(|_, _| TestList(state.clone(), Trackpad::default()));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    state.scroll_to(gpui::ListOffset {
        item_ix: 1,
        offset_in_item: px(12.),
    });
    diff.apply(&state);
    let after = state.logical_scroll_top();
    assert_eq!(after.item_ix, 3);
    assert_eq!(after.offset_in_item, px(12.));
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

#[cfg(target_os = "linux")]
mod wayland {
    use std::time::Duration;

    use super::*;

    fn input(cx: &mut VisualTestContext, deltas: &[f32]) {
        cx.update(|window, cx| {
            for dy in deltas {
                let event = ScrollEvent {
                    position: point(px(50.), px(50.)),
                    delta: ScrollDelta::Pixels(point(px(0.), px(*dy))),
                    touch_phase: TouchPhase::Moved,
                    ..Default::default()
                };
                window.dispatch_event(PlatformInput::Scroll(event), cx);
            }
            window.draw(cx).clear(cx);
        });
    }

    fn frame(cx: &mut VisualTestContext, millis: u64) -> usize {
        cx.background_executor
            .advance_clock(Duration::from_millis(millis));
        cx.update(|window, cx| {
            let count = window.simulate_next_frame(cx);
            window.draw(cx).clear(cx);
            count
        })
    }

    #[gpui::test]
    fn moved_only_burst_advances_between_packets_and_settles(cx: &mut TestAppContext) {
        let (state, cx) = mount(cx, ScrollMode::VirtualizedTop);
        input(cx, &[-16., -16.5]);
        let mut offset = -state.scroll_px_offset_for_scrollbar().y;
        assert!(offset > px(0.) && offset < px(16.));
        for _ in 0..4 {
            assert_eq!(frame(cx, 8), 1);
            let next = -state.scroll_px_offset_for_scrollbar().y;
            assert!(next > offset && next - offset < px(10.));
            offset = next;
        }
        assert_eq!(offset, px(32.5));
        assert_eq!(frame(cx, 16), 0);
    }

    #[gpui::test]
    fn steady_packets_fill_the_frames_between_them(cx: &mut TestAppContext) {
        let (state, cx) = mount(cx, ScrollMode::VirtualizedTop);
        for burst in 0..6 {
            input(cx, &[-10., -6.]);
            for _ in 0..2 {
                let before = state.scroll_px_offset_for_scrollbar().y;
                frame(cx, 8);
                if burst >= 2 {
                    assert_eq!(before - state.scroll_px_offset_for_scrollbar().y, px(8.));
                }
            }
        }
        frame(cx, 80);
        assert_eq!(state.scroll_px_offset_for_scrollbar().y, px(-96.));
        assert_eq!(frame(cx, 16), 0);
    }

    #[gpui::test]
    fn reversing_clamps_each_packet_and_leaves_no_drift(cx: &mut TestAppContext) {
        let (state, cx) = mount(cx, ScrollMode::VirtualizedTop);
        input(cx, &[-1050., 12.75]);
        assert_eq!(state.scroll_px_offset_for_scrollbar().y, px(-987.25));
        input(cx, &[30.25, 2., -10.]);
        frame(cx, 40);
        assert_eq!(state.scroll_px_offset_for_scrollbar().y, px(-965.));
    }

    #[gpui::test]
    fn subpixel_burst_can_leave_and_rejoin_a_streaming_tail(cx: &mut TestAppContext) {
        let (state, cx) = mount(cx, ScrollMode::VirtualizedTail);
        state.scroll_to_end();
        input(cx, &[0.5, 0.75, 0.75, 0.5]);
        frame(cx, 8);
        frame(cx, 8);
        frame(cx, 16);
        assert_eq!(state.scroll_px_offset_for_scrollbar().y, px(-997.5));
        assert!(!state.is_following_tail());
        input(cx, &[-50.]);
        frame(cx, 40);
        assert!(state.is_following_tail());
        assert_eq!(frame(cx, 8), 0);
    }

    #[gpui::test]
    fn scrollbar_drag_cancels_queued_motion(cx: &mut TestAppContext) {
        let (state, cx) = mount(cx, ScrollMode::VirtualizedTop);
        input(cx, &[-40.]);
        let before = state.scroll_px_offset_for_scrollbar();
        state.scrollbar_drag_started();
        frame(cx, 16);
        state.scrollbar_drag_ended();
        frame(cx, 16);
        assert_eq!(state.scroll_px_offset_for_scrollbar(), before);
    }

    #[gpui::test]
    fn reduced_motion_stays_immediate(cx: &mut TestAppContext) {
        let (state, cx) = mount(cx, ScrollMode::VirtualizedTop);
        cx.update(|_, cx| cx.set_reduce_motion(true));
        input(cx, &[-40.5]);
        assert_eq!(state.scroll_px_offset_for_scrollbar().y, px(-40.5));
        assert_eq!(frame(cx, 16), 0);
    }
}

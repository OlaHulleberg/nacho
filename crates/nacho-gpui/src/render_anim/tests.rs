use std::time::{Duration, Instant};

use gpui::{TestAppContext, WindowVisibility};
use nacho_contracts::ui::{TextMotion, TextMotionKind, UiTone};

use super::MotionMode;
use super::leaf::{
    AnimatedLeaf, LeafClock, REPEAT_FRAME_INTERVAL, UNFOCUSED_REPEAT_FRAME_INTERVAL,
};
use super::text::{TextTick, next_tick};

#[test]
fn motion_mode_resolves_active_throttled_and_paused() {
    let cases = [
        ((true, true, false), MotionMode::Active),
        ((true, false, false), MotionMode::Throttled),
        ((false, true, false), MotionMode::Paused),
        ((false, false, false), MotionMode::Paused),
        ((true, true, true), MotionMode::Paused),
        ((true, false, true), MotionMode::Paused),
    ];
    for ((visible, active, reduced), expected) in cases {
        assert_eq!(MotionMode::resolve(visible, active, reduced), expected);
    }
}

#[test]
fn spinner_clock_throttles_without_resetting_phase_and_pauses_when_hidden() {
    let base = Instant::now();
    let mut spinner = LeafClock::with_frame_delays(vec![40; 60], true);

    let f0 = spinner.sample(base, MotionMode::Active);
    assert_eq!(
        (f0.frame_index, f0.next_delay),
        (0, Some(Duration::from_millis(40)))
    );
    assert!(f0.shimmer_phase.is_some());

    let f1 = spinner.sample(base + Duration::from_millis(40), MotionMode::Throttled);
    assert_eq!(
        (f1.frame_index, f1.next_delay),
        (1, Some(UNFOCUSED_REPEAT_FRAME_INTERVAL))
    );
    assert!(f1.shimmer_phase.is_some());

    let f3 = spinner.sample(base + Duration::from_millis(120), MotionMode::Throttled);
    assert_eq!(
        (f3.frame_index, f3.next_delay),
        (3, Some(UNFOCUSED_REPEAT_FRAME_INTERVAL))
    );

    let f4 = spinner.sample(base + Duration::from_millis(160), MotionMode::Active);
    assert_eq!(
        (f4.frame_index, f4.next_delay),
        (4, Some(Duration::from_millis(40)))
    );

    let paused = spinner.sample(base + Duration::from_millis(200), MotionMode::Paused);
    assert_eq!(
        (paused.frame_index, paused.shimmer_phase, paused.next_delay),
        (0, None, None)
    );
}

#[test]
fn spin_icon_clock_throttles_and_preserves_rotation_phase() {
    let base = Instant::now();
    let mut spin_icon = LeafClock::for_spin_icon(800);
    let active = spin_icon.sample(base, MotionMode::Active);
    assert_eq!(active.next_delay, Some(REPEAT_FRAME_INTERVAL));
    let throttled = spin_icon.sample(base + Duration::from_millis(200), MotionMode::Throttled);
    assert!((throttled.rotation_turns - 0.25).abs() < 1e-4);
    assert_eq!(throttled.next_delay, Some(UNFOCUSED_REPEAT_FRAME_INTERVAL));
}

#[test]
fn text_motion_tick_throttles_and_settles_when_unfocused() {
    let pulse = TextMotion {
        token: "t1".into(),
        effect: TextMotionKind::TintPulse,
        duration_ms: 1800,
        delay_ms: 120,
        tint: UiTone::Accent,
    };
    assert_eq!(
        next_tick(&pulse, Duration::from_millis(200), MotionMode::Active),
        TextTick::Timer(REPEAT_FRAME_INTERVAL)
    );
    assert_eq!(
        next_tick(&pulse, Duration::from_millis(200), MotionMode::Throttled),
        TextTick::Timer(UNFOCUSED_REPEAT_FRAME_INTERVAL)
    );
    assert_eq!(
        next_tick(&pulse, Duration::from_millis(200), MotionMode::Paused),
        TextTick::Stop
    );
    assert_eq!(
        next_tick(&pulse, Duration::from_secs(60), MotionMode::Throttled),
        TextTick::Stop
    );

    let rise = TextMotion {
        token: "t2".into(),
        effect: TextMotionKind::TintRise,
        duration_ms: 320,
        delay_ms: 0,
        tint: UiTone::Accent,
    };
    assert_eq!(
        next_tick(&rise, Duration::from_millis(50), MotionMode::Active),
        TextTick::Frame
    );
    assert_eq!(
        next_tick(&rise, Duration::from_millis(50), MotionMode::Throttled),
        TextTick::Timer(UNFOCUSED_REPEAT_FRAME_INTERVAL)
    );
    assert_eq!(
        next_tick(&rise, Duration::from_millis(300), MotionMode::Throttled),
        TextTick::Timer(Duration::from_millis(20))
    );
    assert_eq!(
        next_tick(&rise, Duration::from_millis(320), MotionMode::Throttled),
        TextTick::Stop
    );
    assert_eq!(
        next_tick(&rise, Duration::from_millis(50), MotionMode::Paused),
        TextTick::Stop
    );
}

#[gpui::test]
fn animated_leaf_throttles_when_unfocused_and_pauses_when_hidden(cx: &mut TestAppContext) {
    let ticks = std::rc::Rc::new(std::cell::Cell::new(0_usize));
    let (leaf, cx) = cx.add_window_view(AnimatedLeaf::test_spin_icon);
    let counter = std::rc::Rc::clone(&ticks);
    let _sub = cx.update(|_, cx| cx.observe(&leaf, move |_, _| counter.set(counter.get() + 1)));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(leaf.read_with(cx, |leaf, _| leaf.has_wake() && leaf.has_started()));

    cx.deactivate_window();
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(leaf.read_with(cx, |leaf, _| leaf.has_wake() && leaf.has_started()));

    ticks.set(0);
    cx.background_executor
        .advance_clock(Duration::from_millis(40));
    cx.run_until_parked();
    assert_eq!(ticks.get(), 0);

    cx.background_executor
        .advance_clock(Duration::from_millis(45));
    cx.run_until_parked();
    assert_eq!(ticks.get(), 1);
    assert!(leaf.read_with(cx, |leaf, _| leaf.has_started()));

    cx.simulate_visibility_change(WindowVisibility::Hidden);
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(leaf.read_with(cx, |leaf, _| !leaf.has_wake() && !leaf.has_started()));

    ticks.set(0);
    cx.background_executor
        .advance_clock(Duration::from_millis(500));
    cx.run_until_parked();
    assert_eq!(ticks.get(), 0);

    cx.simulate_visibility_change(WindowVisibility::Visible);
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(leaf.read_with(cx, |leaf, _| leaf.has_wake() && leaf.has_started()));

    cx.update(|_, cx| cx.set_reduce_motion(true));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(leaf.read_with(cx, |leaf, _| !leaf.has_wake() && !leaf.has_started()));
}

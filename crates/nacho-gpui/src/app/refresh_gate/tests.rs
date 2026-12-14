use std::time::{Duration, Instant};

use super::{ACTION_COALESCE_WINDOW, RefreshDecision, RefreshGate};
use crate::transport::RefreshSignal::{ActionFinished, ActionStarted, Event};

fn moments() -> (Instant, Instant, Instant) {
    let start = Instant::now();
    (
        start,
        start + Duration::from_millis(5),
        start + Duration::from_millis(10),
    )
}

#[test]
fn an_event_outside_an_action_fetches_once() {
    let mut gate = RefreshGate::default();
    let (at, fetched, _) = moments();
    assert_eq!(gate.decide(&[Event(at)], at), RefreshDecision::Fetch);
    gate.covered_until = Some(fetched);
    assert_eq!(gate.decide(&[], fetched), RefreshDecision::Idle);
}

#[test]
fn a_fast_action_coalesces_events_covered_by_its_completion() {
    let mut gate = RefreshGate::default();
    let (started, event, finished_at) = moments();
    assert_eq!(
        gate.decide(&[ActionStarted(started), Event(event)], event),
        RefreshDecision::Defer(ACTION_COALESCE_WINDOW - Duration::from_millis(5))
    );
    let finished = ActionFinished {
        snapshot_started: finished_at,
    };
    assert_eq!(gate.decide(&[finished], finished_at), RefreshDecision::Idle);
}

#[test]
fn an_event_after_the_action_snapshot_started_fetches_when_it_finishes() {
    let mut gate = RefreshGate::default();
    let (started, snap_started, event) = moments();
    assert!(matches!(
        gate.decide(&[ActionStarted(started), Event(event)], event),
        RefreshDecision::Defer(_)
    ));
    let finished = ActionFinished {
        snapshot_started: snap_started,
    };
    assert_eq!(gate.decide(&[finished], event), RefreshDecision::Fetch);
}

#[test]
fn long_running_actions_never_freeze_live_progress_updates() {
    let mut gate = RefreshGate::default();
    let start = Instant::now();
    let progress_at = start + Duration::from_millis(10);
    assert!(matches!(
        gate.decide(&[ActionStarted(start), Event(progress_at)], progress_at),
        RefreshDecision::Defer(_)
    ));
    let after_window = start + ACTION_COALESCE_WINDOW;
    assert_eq!(gate.decide(&[], after_window), RefreshDecision::Fetch);
    gate.covered_until = Some(after_window);
    let later = after_window + Duration::from_millis(20);
    assert_eq!(gate.decide(&[Event(later)], later), RefreshDecision::Fetch);
}

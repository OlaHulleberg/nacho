use super::*;
use crate::app::ConnectionStatus;

fn advance(cx: &mut VisualTestContext, ms: u64) {
    cx.run_until_parked();
    cx.background_executor
        .advance_clock(Duration::from_millis(ms));
    cx.run_until_parked();
}

fn advance_through_gate(cx: &mut VisualTestContext, delay_ms: u64) {
    advance(cx, delay_ms);
    advance(cx, 50);
}

#[gpui::test]
fn a_temporary_first_failure_keeps_starting_until_the_retry_is_ready(cx: &mut TestAppContext) {
    let (view, backend, cx) = start(
        cx,
        TestBackend {
            fail_first: 1,
            ..Default::default()
        },
    );
    settle(cx, |cx| {
        cx.update(|_, cx| view.read(cx).refresh.applied_gen > 0)
    });
    advance(cx, 399);
    assert_eq!(backend.snapshots.load(SeqCst), 1);
    assert!(cx.update(|_, cx| matches!(view.read(cx).connection, ConnectionStatus::Connecting)));
    advance_through_gate(cx, 1);
    settle(cx, |cx| cx.update(|_, cx| view.read(cx).ui_root.is_some()));
    assert_eq!(backend.snapshots.load(SeqCst), 2);
    assert_eq!(backend.updates.load(SeqCst), 0);
}

#[gpui::test]
fn persistent_startup_failure_parks_until_explicit_retry(cx: &mut TestAppContext) {
    let (view, backend, cx) = start(
        cx,
        TestBackend {
            fail_first: 2,
            ..Default::default()
        },
    );
    settle(cx, |cx| {
        cx.update(|_, cx| view.read(cx).refresh.applied_gen > 0)
    });
    advance_through_gate(cx, 400);
    settle(cx, |cx| {
        cx.update(|_, cx| matches!(view.read(cx).connection, ConnectionStatus::Error(_)))
    });
    advance(cx, 60_000);
    assert_eq!(backend.snapshots.load(SeqCst), 2);
    cx.update(|_, cx| {
        view.update(cx, |app, cx| {
            app.refresh_snapshot(cx);
            assert!(matches!(app.connection, ConnectionStatus::Connecting));
        })
    });
    advance(cx, 100);
    settle(cx, |cx| cx.update(|_, cx| view.read(cx).ui_root.is_some()));
    assert_eq!(backend.snapshots.load(SeqCst), 3);
    assert_eq!(backend.actions.load(SeqCst), 0);
}

#[gpui::test]
fn no_fetch_until_active_and_a_stalled_poll_cannot_block_resume(cx: &mut TestAppContext) {
    let (active, activity) = tokio::sync::watch::channel(false);
    let (view, backend, cx) = start(
        cx,
        TestBackend {
            activity: Some(activity),
            stall_updates: AtomicBool::new(true),
            ..Default::default()
        },
    );
    advance(cx, 30_000);
    assert_eq!(backend.snapshots.load(SeqCst), 0);
    active.send_replace(true);
    advance(cx, 100);
    settle(cx, |cx| cx.update(|_, cx| view.read(cx).ui_root.is_some()));
    advance_through_gate(cx, 1_000);
    settle(cx, |_| backend.updates.load(SeqCst) == 1);
    assert_eq!(backend.stalled_drops.load(SeqCst), 0);
    active.send_replace(false);
    advance(cx, 10_000);
    settle(cx, |_| backend.stalled_drops.load(SeqCst) == 1);
    assert_eq!(backend.snapshots.load(SeqCst), 1);
    active.send_replace(true);
    advance(cx, 100);
    settle(cx, |cx| {
        backend.updates.load(SeqCst) == 2
            && cx.update(|_, cx| view.read(cx).refresh.synced_version.load(SeqCst) == 1)
    });
    assert_eq!(backend.snapshots.load(SeqCst), 1);
}

#[gpui::test]
fn transient_outage_keeps_the_view_and_recovers_on_an_incremental_poll(cx: &mut TestAppContext) {
    let (view, backend, cx) = mount_with(
        cx,
        TestBackend {
            fail_updates: 1,
            ..Default::default()
        },
    );
    advance_through_gate(cx, 1_000);
    settle(cx, |cx| {
        cx.update(|_, cx| {
            let app = view.read(cx);
            app.ui_root.is_some() && matches!(app.connection, ConnectionStatus::Error(_))
        })
    });
    advance_through_gate(cx, 1_000);
    settle(cx, |cx| {
        cx.update(|_, cx| matches!(view.read(cx).connection, ConnectionStatus::Connected))
    });
    assert_eq!(backend.snapshots.load(SeqCst), 1);
    assert_eq!(backend.updates.load(SeqCst), 2);
    assert_eq!(backend.actions.load(SeqCst), 0);
}

#[gpui::test]
fn leaving_during_backoff_does_not_issue_a_background_retry(cx: &mut TestAppContext) {
    let (active, activity) = tokio::sync::watch::channel(true);
    let (view, backend, cx) = start(
        cx,
        TestBackend {
            activity: Some(activity),
            fail_first: 1,
            ..Default::default()
        },
    );
    settle(cx, |cx| {
        cx.update(|_, cx| view.read(cx).refresh.applied_gen > 0)
    });
    active.send_replace(false);
    advance(cx, 5_000);
    assert_eq!(backend.snapshots.load(SeqCst), 1);
    active.send_replace(true);
    advance(cx, 100);
    settle(cx, |cx| cx.update(|_, cx| view.read(cx).ui_root.is_some()));
    assert_eq!(backend.snapshots.load(SeqCst), 2);
}

#[gpui::test]
fn prefetched_view_is_connected_before_polling(cx: &mut TestAppContext) {
    let seed = serde_json::from_value(json!({"version":37,"root":{"type":"column","children":[]}}))
        .unwrap();
    let (view, backend, cx) = start(
        cx,
        TestBackend {
            seed: Some(seed),
            ..Default::default()
        },
    );
    cx.update(|window, cx| {
        let app = view.read(cx);
        assert!(app.ui_root.is_some());
        assert_eq!(app.connection, ConnectionStatus::Connected);
        assert_eq!(app.refresh.synced_version.load(SeqCst), 37);
        window.draw(cx).clear(cx);
        window.draw(cx).clear(cx);
    });
    settle(cx, |_| backend.updates.load(SeqCst) > 0);
    assert_eq!(backend.frames.load(SeqCst), 1);
    assert_eq!(backend.snapshots.load(SeqCst), 0);
    assert_eq!(*backend.since.lock().unwrap(), Some(37));
}

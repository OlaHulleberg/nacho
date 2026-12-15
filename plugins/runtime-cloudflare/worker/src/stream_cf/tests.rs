use super::*;
use futures_channel::mpsc::TryRecvError;

fn next(rx: &mut Receiver<SseChunk>) -> Value {
    let bytes = rx.try_recv().unwrap().unwrap();
    let text = std::str::from_utf8(&bytes).unwrap();
    serde_json::from_str(
        text.strip_prefix("data: ")
            .unwrap()
            .strip_suffix("\n\n")
            .unwrap(),
    )
    .unwrap()
}

#[test]
fn single_writer_even_without_sinks_and_stale_guards_cannot_end_new_runs() {
    let hub = StreamHub::default();
    assert!(hub.attach("s").is_none());
    let guard = hub.try_begin_turn("s", 71).unwrap();
    assert!(hub.is_root_session("s"));
    assert!(hub.clone().try_begin_turn("s", 0).is_none());
    let _other = hub.try_begin_turn("other", 0).unwrap();
    let mut rx = hub.attach("s").unwrap();
    assert_eq!(next(&mut rx)["seq"], 71);
    hub.finish_turn("s", &json!({"type":"done"}));
    assert!(hub.attach("s").is_none());
    let second = hub.try_begin_turn("s", 73).unwrap();
    drop(guard);
    assert!(hub.is_root_session("s"));
    drop(second);
    assert!(hub.attach("s").is_none());
    assert!(hub.is_root_session("other"));
}

#[test]
fn snapshot_precedes_fifo_updates_and_tracks_each_session_independently() {
    let hub = StreamHub::default();
    let _guard = hub.try_begin_turn("root", 40).unwrap();
    let status = json!({"session_id":"root","running":true,"step":2});
    hub.broadcast_status("root", status.clone());
    hub.broadcast_delta("root", "hel");
    hub.broadcast_delta("root", "lo");
    hub.broadcast_exec("root", "stdout", "test", Some("local"));
    hub.broadcast_delta("child", "work");
    hub.broadcast_exec("child", "stderr", "error", None);
    hub.broadcast_event("root", &json!({"kind":"usage_recorded","seq":41}));
    let mut rx = hub.attach("root").unwrap();
    hub.broadcast_delta("root", "!");
    hub.broadcast_exec("root", "stderr", "ing", None);
    hub.broadcast_event("child", &json!({"kind":"message","seq":555}));
    assert_eq!(
        next(&mut rx),
        json!({
            "type":"snapshot","seq":41,"status":status,
            "drafts":{"root":"hello","child":"work"},
            "exec_drafts":{"root":{"text":"test","backend":"local"},"child":{"text":"error","backend":null}}
        })
    );
    assert_eq!(next(&mut rx)["delta"], "!");
    assert_eq!(next(&mut rx)["chunk"], "ing");
    assert_eq!(next(&mut rx)["event"]["seq"], 555);
    let midway = next(&mut hub.attach("root").unwrap());
    assert_eq!(midway["seq"], 41);
    assert_eq!(midway["drafts"], json!({"root":"hello!"}));
    assert_eq!(
        midway["exec_drafts"],
        json!({"root":{"text":"testing","backend":"local"}})
    );
    hub.broadcast_event("root", &json!({"kind":"assistant_message","seq":42}));
    let end = next(&mut hub.attach("root").unwrap());
    assert_eq!(end["seq"], 42);
    assert_eq!(end["drafts"], json!({}));
    assert_eq!(end["exec_drafts"], json!({}));
}

#[test]
fn full_subscriber_is_dropped_without_stalling_live_subscriber() {
    let hub = StreamHub::default();
    let _guard = hub.try_begin_turn("s", 0).unwrap();
    let mut slow = hub.open("s").unwrap();
    let mut live = hub.open("s").unwrap();
    for step in 0..270 {
        hub.broadcast_status("s", json!({"step":step}));
        assert_eq!(next(&mut live)["status"]["step"], step);
    }
    for step in 0..256 {
        assert_eq!(next(&mut slow)["status"]["step"], step);
    }
    assert!(matches!(slow.try_recv(), Err(TryRecvError::Closed)));
    assert!(matches!(live.try_recv(), Err(TryRecvError::Empty)));
}

#[test]
fn terminal_reaches_initiator_and_all_watchers_then_closes() {
    let hub = StreamHub::default();
    for frame in [
        json!({"type":"done","turn":{}}),
        json!({"type":"error","message":"failed"}),
    ] {
        let _guard = hub.try_begin_turn("s", 0).unwrap();
        let mut owner = hub.open("s").unwrap();
        let mut one = hub.attach("s").unwrap();
        let mut two = hub.attach("s").unwrap();
        hub.broadcast_delta("s", "hi");
        hub.finish_turn("s", &frame);
        assert!(hub.attach("s").is_none());
        assert_eq!(next(&mut one)["type"], "snapshot");
        assert_eq!(next(&mut two)["type"], "snapshot");
        for rx in [&mut owner, &mut one, &mut two] {
            assert_eq!(next(rx)["delta"], "hi");
            assert_eq!(next(rx), frame);
            assert!(matches!(rx.try_recv(), Err(TryRecvError::Closed)));
        }
    }
}

#[test]
fn attaching_during_broadcast_never_loses_or_duplicates_a_delta() {
    let hub = StreamHub::default();
    let _guard = hub.try_begin_turn("s", 0).unwrap();
    let start = std::sync::Barrier::new(2);
    let mut rx = std::thread::scope(|scope| {
        scope.spawn(|| {
            start.wait();
            for _ in 0..128 {
                hub.broadcast_delta("s", "x");
            }
        });
        start.wait();
        hub.attach("s").unwrap()
    });
    hub.finish_turn("s", &json!({"type":"done"}));
    let snapshot = next(&mut rx);
    assert_eq!(snapshot["type"], "snapshot");
    let mut draft = snapshot["drafts"]["s"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    loop {
        let frame = next(&mut rx);
        if frame["type"] == "done" {
            break;
        }
        draft.push_str(frame["delta"].as_str().unwrap());
    }
    assert_eq!(draft, "x".repeat(128));
}

#[test]
fn finish_turn_with_meta_enriches_done_and_tracks_child_events() {
    let hub = StreamHub::default();
    let _guard = hub.try_begin_turn("root", 5).unwrap();
    let mut rx = hub.open("root").unwrap();
    hub.broadcast_event("root", &json!({"kind":"message","seq":7}));
    hub.finish_turn_with_meta(
        "root",
        json!({"type":"done","turn":{}}),
        DoneMeta {
            seq: 8,
            has_children: false,
        },
    );
    assert_eq!(next(&mut rx)["event"]["seq"], 7);
    let done = next(&mut rx);
    assert_eq!(done["type"], "done");
    assert_eq!(done["seq"], 8);
    assert_eq!(done["has_children"], false);

    let _guard = hub.try_begin_turn("root", 8).unwrap();
    let mut rx = hub.open("root").unwrap();
    hub.broadcast_event("child", &json!({"kind":"message","seq":1}));
    hub.finish_turn_with_meta(
        "root",
        json!({"type":"done","turn":{}}),
        DoneMeta {
            seq: 8,
            has_children: false,
        },
    );
    assert_eq!(next(&mut rx)["event"]["seq"], 1);
    let done = next(&mut rx);
    assert_eq!(done["has_children"], true);
}

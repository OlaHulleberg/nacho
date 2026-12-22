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

fn untagged<'a>(stream: &'a str, chunk: &'a str, backend: Option<&'a str>) -> ExecChunk<'a> {
    ExecChunk {
        call_id: None,
        stream,
        chunk,
        backend,
    }
}

#[test]
fn snapshot_precedes_fifo_updates_and_tracks_each_session_independently() {
    let hub = StreamHub::default();
    let _guard = hub.try_begin_turn("root", 40).unwrap();
    let status = json!({"session_id":"root","running":true,"step":2});
    hub.broadcast_status("root", status.clone());
    hub.broadcast_delta("root", "hel");
    hub.broadcast_delta("root", "lo");
    hub.broadcast_exec("root", untagged("stdout", "test", Some("local")));
    hub.broadcast_delta("child", "work");
    hub.broadcast_exec("child", untagged("stderr", "error", None));
    hub.broadcast_event("root", &json!({"kind":"usage_recorded","seq":41}));
    let mut rx = hub.attach("root").unwrap();
    hub.broadcast_delta("root", "!");
    hub.broadcast_exec("root", untagged("stderr", "ing", None));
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
fn reasoning_updates_keep_the_current_draft_for_reconnects() {
    let hub = StreamHub::default();
    let _guard = hub.try_begin_turn("s", 0).unwrap();
    hub.broadcast_delta("s", "Answer");
    hub.broadcast_event("s", &json!({"kind":"reasoning_summary","seq":1}));
    let snapshot = next(&mut hub.attach("s").unwrap());
    assert_eq!(snapshot["seq"], 1);
    assert_eq!(snapshot["drafts"]["s"], "Answer");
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

fn drain_frames(rx: &mut Receiver<SseChunk>) -> Vec<Value> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .map(|bytes| {
            let text = String::from_utf8(bytes.unwrap()).unwrap();
            serde_json::from_str(
                text.strip_prefix("data: ")
                    .unwrap()
                    .strip_suffix("\n\n")
                    .unwrap(),
            )
            .unwrap()
        })
        .collect()
}

fn assert_root_frames(frames: &[Value]) {
    assert!(frames.iter().any(|f| f["type"] == "snapshot"));
    assert!(frames.iter().any(|f| f["session_id"] == "root" && f["delta"] == "parent"));
    assert!(frames.iter().any(|f| f["session_id"] == "child-1" && f["delta"] == "one"));
    assert!(frames.iter().any(|f| f["type"] == "event" && f["event"]["kind"] == "message"));
    assert!(frames.iter().any(|f| f["session_id"] == "child-2" && f["delta"] == "two"));
    assert!(frames.iter().any(|f| f["type"] == "event" && f["event"]["seq"] == 11));
    assert!(!frames.iter().any(|f| f["type"] == "done" && f.get("turn").is_some()));
}

#[test]
fn concurrent_siblings_multiplex_into_root_without_closing_parent_or_sibling() {
    let hub = StreamHub::default();
    let root = hub.try_begin_logical_turn("root", "root", 10).unwrap();
    let _child_one = hub.try_begin_logical_turn("child-1", "root", 1).unwrap();
    let child_two = hub.try_begin_logical_turn("child-2", "root", 1).unwrap();
    let mut root_rx = hub.attach("root").unwrap();
    let mut one_rx = hub.attach("child-1").unwrap();
    let mut two_rx = hub.attach("child-2").unwrap();
    hub.broadcast_delta("root", "parent");
    hub.broadcast_delta("child-1", "one");
    hub.broadcast_event("child-1", &json!({"kind":"message","seq":2}));
    hub.finish_turn_with_meta(
        "child-1",
        json!({"type":"done","turn":{"answer":"one"}}),
        DoneMeta { seq: 3, has_children: false },
    );
    assert!(hub.attach("child-1").is_none());
    assert!(hub.is_root_session("root"));
    assert!(hub.is_root_session("child-2"));
    assert!(hub.attach("root").is_some());
    hub.broadcast_delta("child-2", "two");
    hub.broadcast_event("root", &json!({"kind":"assistant_message","seq":11}));
    assert_root_frames(&drain_frames(&mut root_rx));
    assert_eq!(next(&mut one_rx)["type"], "snapshot");
    assert_eq!(next(&mut one_rx)["delta"], "one");
    assert_eq!(next(&mut one_rx)["type"], "event");
    assert_eq!(next(&mut one_rx)["type"], "done");
    assert_eq!(next(&mut two_rx)["type"], "snapshot");
    assert_eq!(next(&mut two_rx)["delta"], "two");
    hub.finish_turn_with_meta(
        "root",
        json!({"type":"done","turn":{"answer":"parent"}}),
        DoneMeta { seq: 11, has_children: true },
    );
    drop(root);
    drop(child_two);
    assert!(hub.attach("root").is_none());
}

#[test]
fn passive_root_attachment_closes_into_root_turn_without_child_completion_ending_it() {
    let hub = StreamHub::default();
    let child = hub.try_begin_logical_turn("child", "root", 1).unwrap();
    let mut root_rx = hub.attach("root").unwrap();
    assert_eq!(next(&mut root_rx)["status"]["running"], false);
    let mut child_rx = hub.attach("child").unwrap();
    hub.broadcast_delta("child", "working");
    hub.broadcast_event("child", &json!({"kind":"message","seq":2}));
    hub.finish_turn_with_meta(
        "child",
        json!({"type":"done","turn":{}}),
        DoneMeta {
            seq: 2,
            has_children: false,
        },
    );
    assert_eq!(next(&mut child_rx)["type"], "snapshot");
    assert_eq!(next(&mut child_rx)["type"], "delta");
    assert_eq!(next(&mut child_rx)["type"], "event");
    assert_eq!(next(&mut child_rx)["type"], "done");
    assert_eq!(next(&mut root_rx)["type"], "delta");
    assert_eq!(next(&mut root_rx)["type"], "event");
    assert!(matches!(root_rx.try_recv(), Err(TryRecvError::Empty)));
    let root = hub.try_begin_logical_turn("root", "root", 5).unwrap();
    hub.broadcast_delta("root", "resumed");
    assert_eq!(next(&mut root_rx)["delta"], "resumed");
    hub.finish_turn_with_meta(
        "root",
        json!({"type":"done","turn":{}}),
        DoneMeta {
            seq: 6,
            has_children: true,
        },
    );
    assert_eq!(next(&mut root_rx)["type"], "done");
    assert!(matches!(root_rx.try_recv(), Err(TryRecvError::Closed)));
    drop(child);
    drop(root);
}

#[test]
fn concurrent_exec_streams_survive_reconnect_until_their_own_result() {
    let hub = StreamHub::default();
    let _guard = hub.try_begin_turn("s", 0).unwrap();
    let mut rx = hub.open("s").unwrap();
    for id in ["first", "second"] {
        hub.broadcast_event("s", &json!({"kind":"tool_call","payload":{"call_id":id}}));
        next(&mut rx);
        hub.broadcast_exec(
            "s",
            ExecChunk {
                call_id: Some(id),
                stream: "stdout",
                chunk: id,
                backend: None,
            },
        );
        assert_eq!(next(&mut rx)["call_id"], id);
    }
    let snapshot = next(&mut hub.attach("s").unwrap());
    assert_eq!(snapshot["exec_drafts"]["s"]["call_id"], "first");
    assert_eq!(snapshot["exec_drafts"]["s"]["others"][0]["text"], "second");
    hub.broadcast_event(
        "s",
        &json!({"kind":"tool_result","payload":{"call_id":"first"}}),
    );
    let snapshot = next(&mut hub.attach("s").unwrap());
    assert_eq!(snapshot["exec_drafts"]["s"]["call_id"], "second");
    assert_eq!(snapshot["exec_drafts"]["s"]["text"], "second");
}

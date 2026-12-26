use super::*;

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
fn corrected_drafts_survive_activity_child_tools_and_reattachment() {
    let hub = StreamHub::default();
    let _guard = hub.try_begin_turn("s", 0).unwrap();
    hub.broadcast_delta("s", "old");
    let mut live = hub.attach("s").unwrap();
    assert_eq!(next(&mut live)["drafts"]["s"], "old");
    hub.broadcast_text("s", "corrected", true);
    let replacement = next(&mut live);
    assert_eq!(replacement["type"], "assistant_snapshot");
    assert_eq!(replacement["text"], "corrected");
    hub.broadcast_delta("s", " ☀");
    for (seq, kind, parent) in [
        (1, "agent_activity", Value::Null),
        (2, "tool_update", Value::Null),
        (3, "tool_call", json!("c")),
        (4, "tool_result", json!("c")),
    ] {
        hub.broadcast_event(
            "s",
            &json!({"session_id":"s","seq":seq,"kind":kind,"payload":{"parent_id":parent}}),
        );
    }
    let mut reattached = hub.attach("s").unwrap();
    assert_eq!(next(&mut reattached)["drafts"]["s"], "corrected ☀");
    hub.broadcast_text("s", "", true);
    assert_eq!(next(&mut reattached)["text"], "");
    hub.broadcast_delta("s", "after");
    let mut again = hub.attach("s").unwrap();
    assert_eq!(next(&mut again)["drafts"]["s"], "after");
    hub.broadcast_event(
        "s",
        &json!({"session_id":"s","seq":5,"kind":"assistant_message","payload":{"content":"after"}}),
    );
    assert!(next(&mut hub.attach("s").unwrap())["drafts"]["s"].is_null());
}

#[test]
fn followups_reach_active_and_passive_subscribers_and_reconnect() {
    let hub = StreamHub::default();
    let _guard = hub.try_begin_logical_turn("child", "root", 0).unwrap();
    let mut active = hub.open_with_followups("child", None).unwrap();
    hub.broadcast_followups("child", None, json!({"session_id":"child","rev":4}));
    next(&mut active);
    let mut passive = hub.attach("root").unwrap();
    assert_eq!(next(&mut passive)["followups"]["child"]["rev"],4);
    let state = json!({"session_id":"child","rev":5,"items":[]});
    hub.broadcast_followups("child", None, state.clone());
    assert_eq!(next(&mut active)["state"], state);
    assert_eq!(next(&mut passive)["state"], state);
    assert_eq!(
        next(&mut hub.attach("child").unwrap())["followups"]["child"],
        state
    );
}

#[test]
fn proxy_context_updates_keep_live_drafts() {
    let mut channel = Channel::default();
    channel.apply_delta("s", "partial", false);
    let frame = json!({"event_kind":"context_updated","type":"context_updated","prompt_tokens":18});
    let kind = proxy_event_kind(&frame).unwrap();
    assert_eq!(kind, "context_updated");
    channel.apply_event("s", &json!({"kind":kind,"payload":frame}), true);
    assert_eq!(channel.drafts["s"], "partial");
}

#[test]
fn open_with_followups_delivers_initial_state_without_full_snapshot() {
    let hub = StreamHub::default();
    let _guard = hub.try_begin_turn("s", 0).unwrap();
    let state = json!({"session_id":"s","rev":3,"items":[]});
    let mut rx = hub.open_with_followups("s", Some(state.clone())).unwrap();
    assert_eq!(
        next(&mut rx),
        json!({"type":"followups","session_id":"s","state":state})
    );
    hub.broadcast_delta("s", "text");
    assert_eq!(next(&mut rx)["type"], "delta");
}

#[test]
fn attach_seeds_root_followups_when_missing_from_active_or_passive_channel() {
    for sid in ["root", "child"] {
        let hub = StreamHub::default();
        let _guard = hub.try_begin_logical_turn(sid, "root", 0).unwrap();
        hub.seed_followups("root", json!({"rev":2}));
        let mut rx = hub.attach("root").unwrap();
        assert_eq!(next(&mut rx)["followups"]["root"]["rev"], 2);
        hub.broadcast_followups("root", None, json!({"rev":4}));
        hub.seed_followups("root", json!({"rev":3}));
        assert_eq!(
            next(&mut hub.attach("root").unwrap())["followups"]["root"]["rev"],
            4
        );
    }
}

#[test]
fn child_followup_broadcast_with_explicit_root_reaches_root_without_prior_turn() {
    for sid in ["root", "sibling"] {
        let hub = StreamHub::default();
        let _guard = hub.try_begin_logical_turn(sid, "root", 0).unwrap();
        let mut rx = hub.attach("root").unwrap();
        next(&mut rx);
        hub.broadcast_followups("child", Some("root"), json!({"rev":1}));
        assert_eq!(next(&mut rx)["session_id"], "child");
        assert_eq!(
            next(&mut hub.attach("root").unwrap())["followups"]["child"]["rev"],
            1
        );
    }
}

#![allow(clippy::unwrap_used)]

use super::*;

fn event(seq: u64, kind: &str, payload: Value) -> SessionEvent {
    SessionEvent {
        session_id: "thread".into(),
        seq,
        kind: kind.into(),
        payload,
    }
}

fn render(events: &[SessionEvent], running: bool) -> String {
    let providers = ProvidersView {
        state: crate::providers::fallback(),
        voice: Default::default(),
        session_id: Some("thread".into()),
        pinned: Vec::new(),
        engine: None,
    };
    let sub = SubagentsInput {
        tasks: &[],
        expanded: &BTreeSet::new(),
        now_ms: 1000,
    };
    let history = build_history(events, &BTreeMap::new(), &providers, sub, running);
    serde_json::to_string(&history.nodes).unwrap()
}

#[test]
fn independent_sources_and_interleaved_calls_keep_arguments_progress_and_results() {
    let mut events = vec![
        event(1, "user_message", json!({"content":"hello"})),
        event(2, "tool_call", json!({"call_id":"a","name":"custom"})),
        event(
            3,
            "tool_call",
            json!({"call_id":"a","source":"external","tool":"custom"}),
        ),
        event(
            4,
            "tool_call",
            json!({"call_id":"b","source":"external","tool":"custom"}),
        ),
        event(
            5,
            "tool_update",
            json!({"call_id":"a","source":"external","tool":"custom","output_delta":"start "}),
        ),
        event(
            6,
            "tool_update",
            json!({"call_id":"a","source":"external","tool":"custom","output_delta":"here","arguments":{"path":"revised.rs"}}),
        ),
        event(
            7,
            "tool_result",
            json!({"call_id":"b","source":"external","tool":"custom","ok":false,"status":"failed","content":[{"type":"diff","path":"other.rs","newText":"correction"}]}),
        ),
        event(
            8,
            "tool_result",
            json!({"call_id":"a","result":{"ok":true,"output":"native result"}}),
        ),
    ];
    let live = render(&events, true);
    for expected in ["revised.rs", "start here", "native result", "correction"] {
        assert!(live.contains(expected), "{expected} missing: {live}");
    }
    events.push(event(9,"tool_update",json!({"call_id":"a","source":"external","tool":"custom","output_snapshot":"corrected output"})));
    let live = render(&events, true);
    assert!(live.contains("corrected output"));
    assert!(live.contains("revised.rs"));
    assert!(!live.contains("start here"));
    events.push(event(10,"tool_result",json!({"call_id":"a","source":"external","tool":"custom","ok":true,"status":"completed","output":"first result"})));
    let index = collect_tools(&events);
    assert_eq!(index.results.len(), 3);
    assert!(render(&events, false).contains("revised.rs"));
    assert_eq!(index.results[&3].output, "first result");
    assert_eq!(index.results[&4].ok, Some(false));
    assert!(index.duplicate_calls.is_empty());
    assert!(index.duplicate_ids.contains(&3));
}

#[test]
fn plan_replacements_retries_commands_and_partial_answers_survive_settled_render() {
    let activity = |seq, kind: &str, data: Value| {
        event(seq, "agent_activity", json!({"kind":kind,"data":data}))
    };
    let events = vec![
        event(1, "user_message", json!({"content":"do it"})),
        activity(
            2,
            "plan",
            json!({"plan":{"planId":"one","content":"initial"}}),
        ),
        activity(
            3,
            "plan",
            json!({"plan":{"planId":"two","content":"second"}}),
        ),
        activity(
            4,
            "plan",
            json!({"sessionUpdate":"plan_removed","planId":"one"}),
        ),
        activity(5, "retry", json!({"message":"retrying later"})),
        activity(6, "retry", Value::Null),
        activity(
            7,
            "commands",
            json!({"availableCommands":[{"name":"compact"}]}),
        ),
        activity(8, "notice", json!({"title":"Connection restored"})),
        event(9, "assistant_message", json!({"content":"partial answer"})),
        event(
            10,
            "error",
            json!({"content":"Token limit","stop":{"reason":"max_tokens"}}),
        ),
    ];
    let text = render(&events, false);
    for expected in [
        "second",
        "/compact",
        "Connection restored",
        "partial answer",
        "Response truncated at the token limit",
    ] {
        assert!(text.contains(expected), "{expected} missing: {text}");
    }
    assert!(!text.contains("initial"));
    assert!(!text.contains("retrying later"));
    assert!(!text.contains("Request failed"));
    let partial = render(&events[8..], false);
    assert!(!partial.contains("turn-work"));
}

#[test]
fn tool_and_message_images_have_a_renderable_source() {
    let image = json!({"type":"image","mimeType":"image/png","data":"aW1hZ2U="});
    let events = vec![
        event(
            1,
            "agent_activity",
            json!({"kind":"content","data":{"content":image}}),
        ),
        event(
            2,
            "tool_call",
            json!({"call_id":"a","source":"external","tool":"example"}),
        ),
        event(
            3,
            "tool_result",
            json!({"call_id":"a","source":"external","ok":true,"tool":"example","content":[{"type":"content","content":image}]}),
        ),
    ];
    assert_eq!(render(&events, false).matches("aW1hZ2U=").count(), 2);
}

fn child_events() -> Vec<SessionEvent> {
    let activity = |seq, kind: &str, data: Value| {
        event(
            seq,
            "agent_activity",
            json!({"operation_id":"x","kind":kind,"data":data}),
        )
    };
    vec![
        event(
            1,
            "assistant_message",
            json!({"operation_id":"x","segment_id":"a","content":"remove me"}),
        ),
        event(
            2,
            "assistant_message",
            json!({"operation_id":"y","segment_id":"a","content":"keep me"}),
        ),
        activity(
            3,
            "segment_revision",
            json!({"segment_id":"a","text":"corrected"}),
        ),
        activity(
            4,
            "subagent",
            json!({"childSessionId":"c","title":"Reviewer","status":"running"}),
        ),
        activity(
            5,
            "subagent",
            json!({"childSessionId":"c","update":{"content":{"text":"hello "}}}),
        ),
        activity(
            6,
            "subagent",
            json!({"childSessionId":"c","update":{"content":{"text":"world"}}}),
        ),
        activity(
            7,
            "subagent",
            json!({"childSessionId":"c","status":"completed"}),
        ),
        activity(
            8,
            "subagent",
            json!({"sessionId":"b","title":"Helper","state":{"state":"requires_action"}}),
        ),
    ]
}

#[test]
fn child_status_content_and_revisions_keep_distinct_owners() {
    let activity = |seq, kind: &str, data: Value| {
        event(
            seq,
            "agent_activity",
            json!({"operation_id":"x","kind":kind,"data":data}),
        )
    };
    let mut events = child_events();
    events.extend([
        activity(9, "authentication", json!({"state":"unauthenticated"})),
        activity(
            10,
            "session_message",
            json!({"sessionUpdate":"session_message_chunk","messageId":"m","content":{"text":"old content"}}),
        ),
        activity(
            11,
            "session_message",
            json!({"sessionUpdate":"session_message","messageId":"m","content":null}),
        ),
        activity(
            12,
            "compaction",
            json!({"compactionId":"a","status":"started"}),
        ),
        activity(
            13,
            "compaction",
            json!({"compactionId":"a","content":{"text":"first summary"}}),
        ),
        activity(
            14,
            "compaction",
            json!({"compactionId":"a","status":"completed","summary":[{"type":"text","text":"final summary"}]}),
        ),
    ]);
    let text = render(&events, true);
    for s in [
        "keep me",
        "corrected",
        "Reviewer",
        "hello world",
        "completed",
        "Helper",
        "requires_action",
        "Sign-in required",
        "final summary",
    ] {
        assert!(text.contains(s), "{s}: {text}");
    }
    for s in ["remove me", "first summary", "old content"] {
        assert!(!text.contains(s));
    }
}

#[test]
fn sparse_result_keeps_the_initial_tool_and_arguments_and_last_streamed_output() {
    let item = |seq, kind, mut data: Value| {
        data["source"] = json!("external");
        data["call_id"] = json!("one");
        event(seq, kind, data)
    };
    let events = [
        item(
            1,
            "tool_call",
            json!({"tool":"inspect_fixture","arguments":{"path":"original.rs"}}),
        ),
        item(2, "tool_update", json!({"output_delta":"check "})),
        item(3, "tool_update", json!({"output_delta":"complete"})),
        item(4, "tool_result", json!({"ok":true,"status":"completed"})),
    ];
    for end in [3, 4] {
        let view = render(&events[..end], end != 4);
        for expected in ["original.rs", "inspect_fixture", "check complete"] {
            assert!(view.contains(expected), "{expected} missing: {view}");
        }
    }
}

#[test]
fn subagent_completions_keep_event_order_snapshots_and_child_links() {
    let update = |seq, revision, state: &str, preview: &str| {
        event(
            seq,
            "delegated_task_updated",
            json!({
                "task_id":"task","child_session_id":"child","parent_session_id":"thread",
                "title":"Review","revision":revision,"work_state":state,"summary":preview,
                "timestamp_ms":1000 + seq,"started_at_ms":500,"finished_at_ms":1000
            }),
        )
    };
    let events = [
        event(1, "user_message", json!({"content":"start"})),
        update(2, 1, "working", "not ready"),
        update(3, 2, "waiting_for_children", "not finished"),
        event(4, "assistant_message", json!({"content":"before result"})),
        update(5, 3, "result_available", "first review"),
        update(6, 3, "result_available", "duplicate"),
        event(7, "assistant_message", json!({"content":"after result"})),
        update(8, 4, "working", "followup"),
        update(9, 5, "failed", "second review"),
        update(10, 3, "result_available", "stale"),
        update(11, 6, "cancelled", "stopped"),
        event(
            12,
            "user_message",
            json!({"content":"[Delegated Subagent Results] internal"}),
        ),
    ];
    for running in [true, false] {
        let view = render(&events, running);
        let at = |s: &str| view.find(s).unwrap();
        assert!(at("before result") < at("Subagent completed"));
        assert!(at("first review") < at("after result"));
        assert!(at("after result") < at("Subagent failed"));
        assert!(at("second review") < at("Subagent cancelled"));
        assert_eq!(view.matches("select_session").count(), 3);
        assert!(view.contains(r#""session_id":"child""#));
        assert!(view.contains(r#""hover_timestamp_ms":1005"#));
        for hidden in [
            "not ready",
            "not finished",
            "duplicate",
            "stale",
            "internal",
        ] {
            assert!(!view.contains(hidden), "{hidden}");
        }
    }
}
